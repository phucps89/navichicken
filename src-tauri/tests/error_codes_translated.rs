//! Every error code nc-core can send over IPC must have a translation
//! (`errors.<code>`) in both UI languages.

use std::collections::BTreeSet;
use std::path::Path;

fn repo_file(rel: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(rel)
}

/// The string constants declared in `pub mod codes { .. }` of nc-core's error.rs.
/// Read from source, so a newly added code is picked up without a list to update.
fn nc_core_codes() -> BTreeSet<String> {
    let src = std::fs::read_to_string(repo_file("crates/nc-core/src/error.rs")).unwrap();
    let body = src
        .split_once("pub mod codes {")
        .expect("codes module")
        .1
        .split_once("\n}")
        .expect("end of codes module")
        .0;
    regex::Regex::new(r#"pub const [A-Z0-9_]+: &str =\s*"([^"]+)""#)
        .unwrap()
        .captures_iter(body)
        .map(|c| c[1].to_owned())
        .collect()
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
fn every_nc_core_error_code_has_vi_and_en_translation() {
    let codes = nc_core_codes();
    assert!(codes.len() >= 45, "parsed only {} codes", codes.len());
    for lang in ["vi", "en"] {
        let keys = translation_keys(lang);
        let missing: Vec<_> = codes
            .iter()
            .filter(|c| !keys.contains(&format!("errors.{c}")))
            .collect();
        assert!(missing.is_empty(), "{lang}.json lacks errors.{missing:?}");
    }
}
