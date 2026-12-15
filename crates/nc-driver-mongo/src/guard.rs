//! Write guard for aggregation pipelines.
//!
//! `$out` and `$merge` write to a collection, so a read-only connection must
//! refuse any pipeline that contains one, however deeply it is nested. A
//! pipeline that cannot be classified is treated as a write (spec §10).

use bson::Bson;
use nc_core::document::JsonInput;
use nc_core::{NcResult, StatementKind};

use crate::shell_json;

const INVALID: &str = "invalid";

/// The first write stage in `pipeline`: `Some("$out")` or `Some("$merge")`,
/// or `Some("invalid")` for a stage that is not a single-key document or a
/// sub-pipeline that is not an array of such stages. Looks into `$facet`
/// branches, `$lookup.pipeline` and `$unionWith.pipeline` at any depth.
pub fn pipeline_write_stage(pipeline: &[Bson]) -> Option<&'static str> {
    pipeline.iter().find_map(stage_write)
}

/// Classifies pipeline text: `Write` when it holds a write stage (see
/// [`pipeline_write_stage`]), `Read` otherwise. Text that is not an array of
/// documents is a `mongo.json_invalid` error.
pub fn classify_pipeline(text: &str) -> NcResult<StatementKind> {
    let Bson::Array(stages) = shell_json::parse(text, JsonInput::Pipeline)? else {
        unreachable!("a pipeline always parses to an array");
    };
    Ok(match pipeline_write_stage(&stages) {
        Some(_) => StatementKind::Write,
        None => StatementKind::Read,
    })
}

fn stage_write(stage: &Bson) -> Option<&'static str> {
    let Bson::Document(doc) = stage else {
        return Some(INVALID);
    };
    if doc.len() != 1 {
        return Some(INVALID);
    }
    let (name, body) = doc.iter().next()?;
    match name.as_str() {
        "$out" => Some("$out"),
        "$merge" => Some("$merge"),
        "$facet" => match body {
            Bson::Document(branches) => branches.values().find_map(sub_pipeline_write),
            _ => Some(INVALID),
        },
        "$lookup" => match body {
            Bson::Document(spec) => spec.get("pipeline").and_then(sub_pipeline_write),
            _ => Some(INVALID),
        },
        "$unionWith" => match body {
            Bson::String(_) => None,
            Bson::Document(spec) => spec.get("pipeline").and_then(sub_pipeline_write),
            _ => Some(INVALID),
        },
        _ => None,
    }
}

fn sub_pipeline_write(value: &Bson) -> Option<&'static str> {
    match value {
        Bson::Array(stages) => pipeline_write_stage(stages),
        _ => Some(INVALID),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nc_core::codes;

    #[test]
    fn guard_blocks_out_merge_anywhere() {
        for p in [
            r#"[{$match:{}},{$out:"x"}]"#,
            r#"[{$merge:{into:"x"}}]"#,
            r#"[{$facet:{a:[{$match:{}}],b:[{$out:"x"}]}}]"#,
            r#"[{$lookup:{from:"c",pipeline:[{$merge:"x"}],as:"y"}}]"#,
            r#"[{$unionWith:{coll:"c",pipeline:[{$out:"x"}]}}]"#,
            r#"[{"$merge":{into:"x"}}]"#,
            r#"[{$match:{}, $out:"x"}]"#,
            // nested: $lookup inside $facet inside $unionWith
            r#"[{$unionWith:{coll:"c",pipeline:[{$facet:{a:[{$lookup:{from:"d",pipeline:[{$out:"x"}],as:"y"}}]}}]}}]"#,
            // malformed sub-pipelines and stages are unclassifiable
            r#"[{$facet:{a:{$out:"x"}}}]"#,
            r#"[{$lookup:{from:"c",pipeline:{$match:{}},as:"y"}}]"#,
            r#"[{$unionWith:{coll:"c",pipeline:"x"}}]"#,
            r#"[{$facet:[1]}]"#,
            r#"[{}]"#,
        ] {
            assert_eq!(classify_pipeline(p).unwrap(), StatementKind::Write, "{p}");
        }
        assert_eq!(
            classify_pipeline(r#"[{$match:{out:"$out"}},{$group:{_id:"$a"}}]"#).unwrap(),
            StatementKind::Read
        );
    }

    #[test]
    fn guard_reads_stay_reads() {
        for p in [
            "[]",
            r#"[{$unionWith:"c"}]"#,
            r#"[{$lookup:{from:"c",localField:"a",foreignField:"b",as:"y"}}]"#,
            r#"[{$facet:{a:[{$match:{$expr:{$eq:["$out","$merge"]}}}]}}]"#,
        ] {
            assert_eq!(classify_pipeline(p).unwrap(), StatementKind::Read, "{p}");
        }
    }

    #[test]
    fn guard_non_document_stage_is_invalid() {
        assert_eq!(pipeline_write_stage(&[Bson::Int32(1)]), Some("invalid"));
        assert_eq!(
            pipeline_write_stage(&[bson::bson!({"$out": "x"})]),
            Some("$out")
        );
        assert_eq!(pipeline_write_stage(&[]), None);
        // The parser itself refuses a non-document stage.
        assert!(classify_pipeline("[1]").is_err());
    }

    #[test]
    fn classify_pipeline_rejects_non_array() {
        let err = classify_pipeline("{}").unwrap_err();
        assert_eq!(err.code, codes::MONGO_JSON_INVALID);
    }
}
