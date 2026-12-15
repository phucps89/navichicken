//! The write side of [`MongoConnection`]
//! ([`DocumentConnection::write`](nc_core::document::DocumentConnection::write)):
//! inserting, replacing, updating and deleting documents, and creating and
//! dropping indexes.
//!
//! * On a read-only connection every [`DocWrite`] is refused with
//!   `safety.read_only_blocked` before its texts are read, so nothing is
//!   sent.
//! * Document, value and index-key texts are shell-JSON, ids canonical
//!   Extended JSON; a bad one is `mongo.json_invalid` before anything is
//!   written (`ReplaceById` reads the stored document first, see below).
//! * `ReplaceById` and `SetFields` address one document by its exact `_id`:
//!   same BSON type and same value (`{_id: {$eq: id, $type: <type>}}`), so
//!   `NumberLong(1)` does not address the document whose `_id` is the Int32
//!   `1`, which the server alone would match numerically. Exactly one
//!   document must match (`edit.affected_rows_mismatch` otherwise).
//! * `ReplaceById` replaces with the update pipeline `[{$replaceWith:
//!   {$literal: doc}}]`, so top-level keys containing `.` or starting with
//!   `$` are written as they are (a plain replacement refuses `$` keys).
//! * Before its text is even parsed, the stored document is read (raw,
//!   element by element) and must survive shell-JSON unchanged
//!   ([`shell_json::round_trips`]); one holding a sub-document shaped like
//!   an Extended JSON wrapper (`{"$oid": …}`, or with such a key among
//!   others) is refused with `mongo.document_not_editable`, as its text,
//!   saved unchanged, would alter it. `SetFields` still edits its other
//!   fields. So is one whose text, read back, is not the stored bytes
//!   (`reason = duplicate_keys`: a repeated field name, which decoding
//!   collapses; `reason = not_round_trippable`: a NaN payload, array keys
//!   out of order), whatever `expected` says.
//! * `SetFields` reads the stored document first and refuses one that
//!   repeats a field name (`mongo.document_not_editable`,
//!   `reason = duplicate_keys`): MongoDB leaves updates of such a document
//!   undefined.
//! * With `expected` (the document the edit started from, as canonical
//!   Extended JSON or shell-JSON), the replace also requires the stored document to still
//!   be that one, byte for byte: the bytes read for the check above must be
//!   the snapshot's, and the update's filter repeats the condition for the
//!   moment in between ([`unchanged_since`], simple collation). One changed
//!   meanwhile, by anyone, is not written (`edit.affected_rows_mismatch`)
//!   and keeps its changes. A snapshot holding a NaN whose bits differ from
//!   the stored one counts as changed (refused, never written).
//!   The filter carries the whole snapshot, so with the replacement the
//!   command is about twice the document: a document near the 16 MiB BSON
//!   limit is refused by the server (its error is passed on).
//! * A replacement whose own `_id` differs from the id (type, value and,
//!   for a document `_id`, field order) is `mongo.id_changed`; one without
//!   `_id` keeps the stored one.
//! * `DeleteByIds` deletes with `{_id: {$in: ids}}` and reports how many
//!   went; ids already gone are not an error (the engine warns
//!   `mongo.documents_missing`). Numerically equal ids of different types
//!   cannot be stored side by side (the `_id` index is unique on the value),
//!   so `$in` can only reach the selected documents.

use std::time::Duration;

use bson::spec::ElementType;
use bson::{Bson, Document, RawDocumentBuf, doc};
use mongodb::error::ErrorKind;
use mongodb::options::{Collation, IndexOptions as MongoIndexOptions};
use mongodb::{Collection, IndexModel};
use nc_core::document::{DocTarget, DocWrite, DocWriteResult, IndexOptions, JsonInput};
use nc_core::{NcError, NcResult, codes};
use serde_json::Value as Json;

use crate::connect::MongoConnection;
use crate::errors::map_err;
use crate::shell_json;

/// Name of the index every collection has on `_id`.
const ID_INDEX: &str = "_id_";
/// Server error code of a collection that does not exist (`NamespaceNotFound`).
const NAMESPACE_NOT_FOUND: i32 = 26;
/// Server error code of an index that does not exist (`IndexNotFound`).
const INDEX_NOT_FOUND: i32 = 27;

/// Applies `op` to the collection `t` (see the module docs).
pub(crate) async fn write(
    conn: &MongoConnection,
    t: &DocTarget,
    op: &DocWrite,
) -> NcResult<DocWriteResult> {
    if conn.read_only() {
        return Err(NcError::new(codes::SAFETY_READ_ONLY_BLOCKED));
    }
    let coll = conn.collection(t)?;
    match op {
        DocWrite::Insert { documents } => insert(&coll, documents).await,
        DocWrite::ReplaceById {
            id,
            document,
            expected,
        } => {
            let id = parse_id(id)?;
            let expected = expected.as_deref().map(parse_expected).transpose()?;
            // First, so the text of such a document (which may not even
            // parse) is refused for what it is.
            let stored = check_editable(&coll, &id).await?;
            let replacement = replacement(&id, document)?;
            let res = match &expected {
                Some(snapshot) => {
                    // Exact: the stored bytes are the snapshot's, or nothing
                    // is written.
                    if stored.as_ref().map(|raw| raw.as_bytes())
                        != Some(to_bytes(snapshot)?.as_slice())
                    {
                        return Err(mismatch(0));
                    }
                    // And still so when the update runs: binary comparison
                    // whatever the collection's default collation.
                    coll.update_one(unchanged_since(&id, snapshot)?, replace_with(replacement))
                        .collation(Collation::builder().locale("simple").build())
                        .await
                }
                None => coll.update_one(by_id(&id), replace_with(replacement)).await,
            }
            .map_err(|e| map_err(&e))?;
            updated(res.matched_count, res.modified_count)
        }
        DocWrite::SetFields { id, set, unset } => {
            let id = parse_id(id)?;
            let update = field_update(set, unset)?;
            if let Some(raw) = find_raw(&coll, &id).await? {
                refuse_duplicate_keys(&raw)?;
            }
            let res = coll
                .update_one(by_id(&id), update)
                .await
                .map_err(|e| map_err(&e))?;
            updated(res.matched_count, res.modified_count)
        }
        DocWrite::DeleteByIds { ids } => {
            let ids = ids
                .iter()
                .map(|id| parse_id(id))
                .collect::<NcResult<Vec<_>>>()?;
            if ids.is_empty() {
                return Ok(DocWriteResult::Deleted { count: 0 });
            }
            let res = coll
                .delete_many(doc! { "_id": { "$in": ids } })
                .await
                .map_err(|e| map_err(&e))?;
            Ok(DocWriteResult::Deleted {
                count: res.deleted_count,
            })
        }
        DocWrite::CreateIndex { keys, options } => {
            let model = index_model(keys, options)?;
            let res = coll.create_index(model).await.map_err(|e| map_err(&e))?;
            Ok(DocWriteResult::IndexCreated {
                name: res.index_name,
            })
        }
        DocWrite::DropIndex { name } => {
            if name == ID_INDEX {
                return Err(NcError::new(codes::MONGO_CANNOT_DROP_ID_INDEX));
            }
            coll.drop_index(name)
                .await
                .map_err(|e| drop_index_error(&e, name))?;
            Ok(DocWriteResult::IndexDropped)
        }
    }
}

/// Refuses to replace a stored document that its text cannot write back
/// unchanged (`mongo.document_not_editable`):
/// - shell-JSON cannot spell it: its text, saved unchanged, would turn a
///   sub-document holding an Extended JSON wrapper key into the wrapped
///   value (and drop that sub-document's other keys);
/// - `reason = duplicate_keys`: a document (at any depth) repeats a field
///   name; decoded, only the last value is kept;
/// - `reason = not_round_trippable`: its text, read back, is not the stored
///   bytes for another reason (a NaN with a payload, array keys that are not
///   `0`, `1`, …).
///
/// The document is read raw and converted element by element, never
/// through serde, which would mistake a wrapper-shaped sub-document for the
/// wrapped value. A document that is not there is left to the replace
/// (`edit.affected_rows_mismatch`). Returns the stored bytes (`None`: no such
/// document).
async fn check_editable(
    coll: &Collection<Document>,
    id: &Bson,
) -> NcResult<Option<RawDocumentBuf>> {
    let Some(raw) = find_raw(coll, id).await? else {
        return Ok(None);
    };
    let doc = Bson::Document(Document::try_from(raw.clone()).map_err(|e| map_err(&e.into()))?);
    if !shell_json::round_trips(&doc) {
        return Err(NcError::new(codes::MONGO_DOCUMENT_NOT_EDITABLE));
    }
    let back = match shell_json::parse(&shell_json::format(&doc, true), JsonInput::Value)? {
        Bson::Document(d) => d,
        _ => return Err(internal("document")),
    };
    if to_bytes(&back)? != raw.as_bytes() {
        refuse_duplicate_keys(&raw)?;
        return Err(not_editable("not_round_trippable"));
    }
    Ok(Some(raw))
}

/// The stored document with exact `_id` `id`, raw (`None`: not there).
async fn find_raw(coll: &Collection<Document>, id: &Bson) -> NcResult<Option<RawDocumentBuf>> {
    coll.clone_with_type::<RawDocumentBuf>()
        .find_one(by_id(id))
        .await
        .map_err(|e| map_err(&e))
}

fn not_editable(reason: &str) -> NcError {
    NcError::new(codes::MONGO_DOCUMENT_NOT_EDITABLE).with_param("reason", reason)
}

/// `mongo.document_not_editable` with `reason = duplicate_keys` when a
/// document in `raw` (itself, or one nested at any depth, in arrays too)
/// repeats a field name. MongoDB leaves queries and updates over such a
/// document undefined, so it is neither replaced nor updated field by field.
fn refuse_duplicate_keys(raw: &bson::RawDocument) -> NcResult<()> {
    fn nested(value: bson::RawBsonRef<'_>) -> NcResult<()> {
        match value {
            bson::RawBsonRef::Document(d) => refuse_duplicate_keys(d),
            bson::RawBsonRef::Array(a) => {
                a.into_iter().try_for_each(|v| nested(v.map_err(raw_err)?))
            }
            _ => Ok(()),
        }
    }
    let mut seen = std::collections::HashSet::new();
    for element in raw {
        let (key, value) = element.map_err(raw_err)?;
        if !seen.insert(key) {
            return Err(not_editable("duplicate_keys"));
        }
        nested(value)?;
    }
    Ok(())
}

fn raw_err(e: bson::raw::Error) -> NcError {
    NcError::new(codes::APP_INTERNAL).with_detail(e.to_string())
}

fn to_bytes(d: &Document) -> NcResult<Vec<u8>> {
    bson::to_vec(d).map_err(|e| NcError::new(codes::APP_INTERNAL).with_detail(e.to_string()))
}

/// `insert_many` of the one or more documents of `text`.
async fn insert(coll: &Collection<Document>, text: &str) -> NcResult<DocWriteResult> {
    let docs = match shell_json::parse(text, JsonInput::Documents)? {
        Bson::Array(items) => items
            .into_iter()
            .map(|item| match item {
                Bson::Document(d) => Ok(d),
                _ => Err(internal("document")),
            })
            .collect::<NcResult<Vec<_>>>()?,
        _ => return Err(internal("documents")),
    };
    if docs.is_empty() {
        return Ok(DocWriteResult::Inserted { count: 0 });
    }
    let res = coll.insert_many(docs).await.map_err(|e| map_err(&e))?;
    Ok(DocWriteResult::Inserted {
        count: res.inserted_ids.len() as u64,
    })
}

fn internal(what: &str) -> NcError {
    NcError::new(codes::APP_INTERNAL).with_detail(format!("unexpected parse result: {what}"))
}

/// The `_id` written as canonical Extended JSON; `mongo.json_invalid`
/// (`what` = `value`) otherwise.
fn parse_id(text: &str) -> NcResult<Bson> {
    let json: Json = serde_json::from_str(text).map_err(|e| {
        NcError::new(codes::MONGO_JSON_INVALID)
            .with_param("what", "value")
            .with_param("line", e.line())
            .with_param("column", e.column())
            .with_detail(format!("invalid Extended JSON: {e}"))
    })?;
    shell_json::from_canonical(&json)
}

/// Whether `a` and `b` are the same BSON value: same type, same value and,
/// in documents, same field order (their bytes are equal).
fn same_bson(a: &Bson, b: &Bson) -> bool {
    let bytes = |v: &Bson| bson::to_vec(&doc! { "v": v.clone() }).ok();
    matches!((bytes(a), bytes(b)), (Some(x), Some(y)) if x == y)
}

/// The filter of the one document whose `_id` is exactly `id`.
fn by_id(id: &Bson) -> Document {
    let type_code = match id.element_type() {
        // `$type` numbers MinKey -1 (its BSON tag is 0xFF).
        ElementType::MinKey => -1,
        t => i32::from(t as u8),
    };
    doc! { "_id": { "$eq": id.clone(), "$type": type_code } }
}

/// The snapshot a guarded `ReplaceById` started from: a document as
/// canonical Extended JSON (a row's `ejson`) or as shell-JSON (the text
/// `mongo_document_text` gives, which reads back to the same BSON);
/// `mongo.json_invalid` otherwise.
fn parse_expected(text: &str) -> NcResult<Document> {
    match shell_json::parse(text, JsonInput::Document)? {
        Bson::Document(d) => Ok(d),
        _ => Err(internal("document")),
    }
}

/// The filter of the document `id` only while it is still `snapshot`, for
/// the moment between the byte comparison (see [`write`]) and the update:
/// `$$ROOT` equal to it (fields compared in order; the update runs with the
/// simple collation, so strings compare as bytes) and of the same BSON size.
/// `$eq` alone takes some different values as equal (Int32 `1` and Double
/// `1.0`, Decimal128 `1.0` and `1.00`, `-0.0` and `0.0`, a string and a
/// symbol); the size catches some of them, the byte comparison all.
/// `$literal` keeps strings starting with `$` from being read as field
/// paths. A document changed since matches nothing, so the replace reports
/// `edit.affected_rows_mismatch`.
fn unchanged_since(id: &Bson, snapshot: &Document) -> NcResult<Document> {
    let size = to_bytes(snapshot)?.len() as i64;
    let mut filter = by_id(id);
    filter.insert(
        "$expr",
        doc! { "$and": [
            { "$eq": ["$$ROOT", { "$literal": snapshot.clone() }] },
            { "$eq": [{ "$bsonSize": "$$ROOT" }, size] },
        ] },
    );
    Ok(filter)
}

/// The replacement document of `text` for the document `id`: its `_id`,
/// when present, must be `id` (`mongo.id_changed`); when absent, `id` is
/// put first, so the stored `_id` stays where it is.
fn replacement(id: &Bson, text: &str) -> NcResult<Document> {
    let Bson::Document(doc) = shell_json::parse(text, JsonInput::Document)? else {
        return Err(internal("document"));
    };
    match doc.get("_id") {
        Some(own) if !same_bson(own, id) => Err(NcError::new(codes::MONGO_ID_CHANGED)),
        Some(_) => Ok(doc),
        None => {
            let mut with_id = doc! { "_id": id.clone() };
            with_id.extend(doc);
            Ok(with_id)
        }
    }
}

/// The update pipeline replacing a document by `replacement`, taken as is
/// (`$literal`). A plain replacement (`replace_one`) cannot hold a top-level
/// key starting with `$`: the server refuses it (error 52, "Consider using an
/// aggregation pipeline with $replaceWith").
fn replace_with(replacement: Document) -> Vec<Document> {
    vec![doc! { "$replaceWith": { "$literal": replacement } }]
}

/// `{$set: {...}, $unset: {...}}` of the dotted paths (`edit.no_changes`
/// when both lists are empty).
fn field_update(set: &[(String, String)], unset: &[String]) -> NcResult<Document> {
    if set.is_empty() && unset.is_empty() {
        return Err(NcError::new(codes::EDIT_NO_CHANGES));
    }
    let mut set_doc = Document::new();
    for (path, value) in set {
        check_path(path)?;
        set_doc.insert(path.clone(), shell_json::parse(value, JsonInput::Value)?);
    }
    let mut unset_doc = Document::new();
    for path in unset {
        check_path(path)?;
        unset_doc.insert(path.clone(), "");
    }
    let mut update = Document::new();
    if !set_doc.is_empty() {
        update.insert("$set", set_doc);
    }
    if !unset_doc.is_empty() {
        update.insert("$unset", unset_doc);
    }
    Ok(update)
}

/// A dotted field path must address a field: no empty segment, none
/// starting with `$` (an operator such as `$[]`, or a key only
/// `ReplaceById` can write). Otherwise `mongo.json_invalid` with `what` =
/// `path`, `params.path`, and the 1-based column of the bad segment.
fn check_path(path: &str) -> NcResult<()> {
    let mut column = 1;
    for segment in path.split('.') {
        if segment.is_empty() || segment.starts_with('$') {
            return Err(NcError::new(codes::MONGO_JSON_INVALID)
                .with_param("what", "path")
                .with_param("path", path)
                .with_param("line", 1)
                .with_param("column", column)
                .with_detail("a field path segment is empty or starts with '$'"));
        }
        column += segment.chars().count() + 1;
    }
    Ok(())
}

fn index_model(keys: &str, options: &IndexOptions) -> NcResult<IndexModel> {
    let Bson::Document(keys) = shell_json::parse(keys, JsonInput::IndexKeys)? else {
        return Err(internal("index keys"));
    };
    let opts = MongoIndexOptions::builder()
        .name(options.name.clone())
        .unique(options.unique.then_some(true))
        .sparse(options.sparse.then_some(true))
        .expire_after(options.ttl_secs.map(Duration::from_secs))
        .build();
    Ok(IndexModel::builder().keys(keys).options(opts).build())
}

/// An index (or collection) that does not exist is `db.object_not_found`
/// (`params.name`).
fn drop_index_error(e: &mongodb::error::Error, name: &str) -> NcError {
    match e.kind.as_ref() {
        ErrorKind::Command(c) if c.code == INDEX_NOT_FOUND || c.code == NAMESPACE_NOT_FOUND => {
            NcError::new(codes::OBJECT_NOT_FOUND)
                .with_param("name", name)
                .with_detail(c.message.clone())
        }
        _ => map_err(e),
    }
}

/// One document was expected to be written, `actual` were.
fn mismatch(actual: u64) -> NcError {
    NcError::new(codes::EDIT_AFFECTED_ROWS_MISMATCH)
        .with_param("statement", 1)
        .with_param("expected", 1)
        .with_param("actual", actual)
}

/// `Updated`, when exactly one document matched.
fn updated(matched: u64, modified: u64) -> NcResult<DocWriteResult> {
    if matched != 1 {
        return Err(mismatch(matched));
    }
    Ok(DocWriteResult::Updated { matched, modified })
}

#[cfg(test)]
mod tests {
    use super::*;
    use bson::oid::ObjectId;

    #[test]
    fn duplicate_keys_are_found_at_any_depth() {
        let mut dup = RawDocumentBuf::new();
        dup.append("k", 1);
        dup.append("k", 2);
        let mut in_array = bson::RawArrayBuf::new();
        in_array.push(1);
        in_array.push(dup.clone());
        let mut deep = RawDocumentBuf::new();
        deep.append("a", 1);
        deep.append("list", in_array);
        for raw in [&dup, &deep] {
            let err = refuse_duplicate_keys(raw).expect_err("duplicate keys");
            assert_eq!(err.code, codes::MONGO_DOCUMENT_NOT_EDITABLE);
            assert_eq!(err.params["reason"], "duplicate_keys");
        }
        let fine = RawDocumentBuf::from_document(&doc! {
            "k": 1, "sub": { "k": 2, "list": [{ "k": 3 }, { "k": 4 }] }
        })
        .unwrap();
        refuse_duplicate_keys(&fine).expect("no repeated name within one document");
    }

    #[test]
    fn ids_are_canonical_extended_json() {
        assert_eq!(parse_id(r#"{"$numberInt":"1"}"#).unwrap(), Bson::Int32(1));
        assert_eq!(parse_id(r#"{"$numberLong":"1"}"#).unwrap(), Bson::Int64(1));
        let oid = ObjectId::parse_str("65a1b2c3d4e5f60718293a4b").unwrap();
        assert_eq!(
            parse_id(r#"{"$oid":"65a1b2c3d4e5f60718293a4b"}"#).unwrap(),
            Bson::ObjectId(oid)
        );
        assert_eq!(parse_id(r#""k""#).unwrap(), Bson::String("k".into()));
        for bad in [
            "",
            "{\"$oid\": ",
            "ObjectId(\"65a1b2c3d4e5f60718293a4b\")",
            r#"{"$numberLong":"x"}"#,
        ] {
            let err = parse_id(bad).expect_err(bad);
            assert_eq!(err.code, codes::MONGO_JSON_INVALID, "{bad}");
            assert_eq!(err.params["what"], "value", "{bad}");
        }
    }

    #[test]
    fn same_bson_is_exact() {
        assert!(same_bson(&Bson::Int32(1), &Bson::Int32(1)));
        assert!(!same_bson(&Bson::Int32(1), &Bson::Int64(1)));
        assert!(!same_bson(&Bson::Int32(1), &Bson::Double(1.0)));
        assert!(!same_bson(&Bson::Double(0.0), &Bson::Double(-0.0)));
        assert!(same_bson(&Bson::Double(f64::NAN), &Bson::Double(f64::NAN)));
        let ab = Bson::Document(doc! { "a": 1, "b": 2 });
        let ba = Bson::Document(doc! { "b": 2, "a": 1 });
        assert_eq!(ab, ba, "Document equality ignores field order");
        assert!(!same_bson(&ab, &ba));
        assert!(same_bson(&ab, &ab.clone()));
    }

    #[test]
    fn by_id_filters_on_type_and_value() {
        assert_eq!(
            by_id(&Bson::Int32(1)),
            doc! { "_id": { "$eq": 1, "$type": 16 } }
        );
        assert_eq!(
            by_id(&Bson::Int64(1)),
            doc! { "_id": { "$eq": 1_i64, "$type": 18 } }
        );
        assert_eq!(
            by_id(&Bson::Double(1.0)),
            doc! { "_id": { "$eq": 1.0, "$type": 1 } }
        );
        assert_eq!(
            by_id(&Bson::MinKey),
            doc! { "_id": { "$eq": Bson::MinKey, "$type": -1 } }
        );
        assert_eq!(
            by_id(&Bson::MaxKey),
            doc! { "_id": { "$eq": Bson::MaxKey, "$type": 127 } }
        );
    }

    #[test]
    fn replacement_checks_and_keeps_the_id() {
        let id = Bson::Int32(1);
        let doc = replacement(&id, "{_id: 1, a: 2}").unwrap();
        assert_eq!(doc, doc! { "_id": 1, "a": 2 });
        // Missing `_id`: put first, before a `$` key.
        let doc = replacement(&id, r#"{$x: 1, "a.b": 2}"#).unwrap();
        assert_eq!(doc.keys().collect::<Vec<_>>(), ["_id", "$x", "a.b"]);
        assert_eq!(doc.get("_id"), Some(&id));
        for changed in [
            "{_id: 2}",
            "{_id: NumberLong(1)}",
            "{_id: 1.0}",
            "{_id: '1'}",
        ] {
            let err = replacement(&id, changed).expect_err(changed);
            assert_eq!(err.code, codes::MONGO_ID_CHANGED, "{changed}");
        }
        let err = replacement(&id, "[1]").expect_err("not a document");
        assert_eq!(err.code, codes::MONGO_JSON_INVALID);
        assert_eq!(err.params["what"], "document");
    }

    #[test]
    fn replacement_is_a_literal_replace_with() {
        let doc = doc! { "_id": 1, "$x": { "$oid": 1 }, "a.b": "$c" };
        assert_eq!(
            replace_with(doc.clone()),
            [doc! { "$replaceWith": { "$literal": doc } }]
        );
    }

    fn pairs(set: &[(&str, &str)]) -> Vec<(String, String)> {
        set.iter()
            .map(|(p, v)| ((*p).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn field_updates() {
        let update = field_update(
            &pairs(&[("a.b", "NumberLong(5)"), ("c", "{x: [1]}")]),
            &["d".to_owned(), "a.c".to_owned()],
        )
        .unwrap();
        assert_eq!(
            update,
            doc! {
                "$set": { "a.b": 5_i64, "c": { "x": [1] } },
                "$unset": { "d": "", "a.c": "" },
            }
        );
        assert_eq!(
            field_update(&pairs(&[("a", "1")]), &[]).unwrap(),
            doc! { "$set": { "a": 1 } }
        );
        assert_eq!(
            field_update(&[], &["a".to_owned()]).unwrap(),
            doc! { "$unset": { "a": "" } }
        );
        let err = field_update(&[], &[]).expect_err("nothing to change");
        assert_eq!(err.code, codes::EDIT_NO_CHANGES);
        let err = field_update(&pairs(&[("a", "{x: }")]), &[]).expect_err("bad value");
        assert_eq!(err.code, codes::MONGO_JSON_INVALID);
        assert_eq!(err.params["what"], "value");
    }

    #[test]
    fn paths_must_address_a_field() {
        for ok in ["a", "a.b", "a.0.b", "_id9$", "with space.日"] {
            assert!(check_path(ok).is_ok(), "{ok}");
        }
        for (bad, column) in [
            ("", "1"),
            ("$x", "1"),
            ("a..b", "3"),
            (".a", "1"),
            ("a.", "3"),
            ("a.$b", "3"),
            ("日.$[]", "3"),
        ] {
            let err = check_path(bad).expect_err(bad);
            assert_eq!(err.code, codes::MONGO_JSON_INVALID, "{bad}");
            assert_eq!(err.params["what"], "path", "{bad}");
            assert_eq!(err.params["path"], bad, "{bad}");
            assert_eq!(err.params["column"], column, "{bad}");
        }
        let err = field_update(&[], &["a.$".to_owned()]).expect_err("unset path");
        assert_eq!(err.params["what"], "path");
    }

    #[test]
    fn index_models() {
        let model = index_model(
            "{a: 1, b: -1}",
            &IndexOptions {
                name: Some("ab".into()),
                unique: true,
                sparse: false,
                ttl_secs: Some(60),
            },
        )
        .unwrap();
        assert_eq!(model.keys, doc! { "a": 1, "b": -1 });
        let opts = model.options.expect("options");
        assert_eq!(opts.name.as_deref(), Some("ab"));
        assert_eq!(opts.unique, Some(true));
        assert_eq!(opts.sparse, None);
        assert_eq!(opts.expire_after, Some(Duration::from_secs(60)));

        let opts = index_model("{a: 1}", &IndexOptions::default())
            .unwrap()
            .options
            .expect("options");
        assert_eq!(opts.name, None);
        assert_eq!(opts.unique, None);
        assert_eq!(opts.expire_after, None);

        let err = index_model("{a: }", &IndexOptions::default()).expect_err("bad keys");
        assert_eq!(err.code, codes::MONGO_JSON_INVALID);
        assert_eq!(err.params["what"], "index_keys");
    }

    #[test]
    fn exactly_one_match() {
        assert_eq!(
            updated(1, 0).unwrap(),
            DocWriteResult::Updated {
                matched: 1,
                modified: 0
            }
        );
        for matched in [0, 2] {
            let err = updated(matched, 0).expect_err("mismatch");
            assert_eq!(err.code, codes::EDIT_AFFECTED_ROWS_MISMATCH);
            assert_eq!(err.params["expected"], "1");
            assert_eq!(err.params["actual"], matched.to_string());
        }
    }
}
