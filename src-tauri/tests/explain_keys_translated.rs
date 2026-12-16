//! Every DDL explanation key (`nc_core::ddl::explain`) must have a
//! translation (`ddl.explain.<key>`) in both UI languages.

use std::collections::BTreeSet;
use std::path::Path;

fn repo_file(rel: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(rel)
}

/// The string constants declared in `pub mod explain { .. }` of nc-core's
/// ddl.rs. Read from source, so a newly added key is picked up without a list
/// to update.
fn explain_keys() -> BTreeSet<String> {
    let src = std::fs::read_to_string(repo_file("crates/nc-core/src/ddl.rs")).unwrap();
    let body = src
        .split_once("pub mod explain {")
        .expect("explain module")
        .1
        .split_once("\n}")
        .expect("end of explain module")
        .0;
    assert!(
        !body.contains("fn ") && !body.contains("mod "),
        "explain module body overran: {body}"
    );
    let keys: BTreeSet<String> = regex::Regex::new(r#"pub const [A-Z0-9_]+: &str =\s*"([^"]+)""#)
        .unwrap()
        .captures_iter(body)
        .map(|c| c[1].to_owned())
        .collect();
    // A constant the pattern misses would go unchecked.
    let declared = body
        .lines()
        .filter(|l| l.trim_start().starts_with("pub const "))
        .count();
    assert_eq!(declared, keys.len(), "unparsed or duplicate explain keys");
    keys
}

/// Flattened `a.b.c` paths of every string leaf in a translation file.
fn flat_keys(v: &serde_json::Value, prefix: &str, out: &mut BTreeSet<String>) {
    match v {
        serde_json::Value::Object(map) => {
            for (k, child) in map {
                let key = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}.{k}")
                };
                flat_keys(child, &key, out);
            }
        }
        serde_json::Value::String(s) if !s.trim().is_empty() => {
            out.insert(prefix.to_owned());
        }
        _ => {}
    }
}

fn translation_keys(lang: &str) -> BTreeSet<String> {
    let path = repo_file(&format!("ui/src/i18n/{lang}.json"));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path:?}: {e}"));
    let json: serde_json::Value = serde_json::from_str(&text).unwrap();
    let mut keys = BTreeSet::new();
    flat_keys(&json, "", &mut keys);
    keys
}

#[test]
fn every_ddl_explain_key_has_vi_and_en_translation() {
    let keys = explain_keys();
    assert!(!keys.is_empty());
    for lang in ["vi", "en"] {
        let translated = translation_keys(lang);
        let missing: Vec<_> = keys
            .iter()
            .filter(|k| !translated.contains(&format!("ddl.explain.{k}")))
            .collect();
        assert!(
            missing.is_empty(),
            "{lang}.json lacks ddl.explain.{missing:?}"
        );
    }
}
