//! Pure: the identity of a profile's settings. The executable and the AHAP script are left out:
//! a change to only those is a runner swap, not a change of the owner.
use serde_json::Value;
use sha2::{Digest, Sha256};

/// SHA-256 (hex) of the canonical JSON of a profile, minus `owner.executable` and
/// `owner.ahap_script`. Key order and whitespace do not matter.
pub fn fingerprint(raw: &str) -> Result<String, &'static str> {
    let mut value: Value = serde_json::from_str(raw).map_err(|_| "profile is not valid JSON")?;
    if let Some(owner) = value.get_mut("owner").and_then(Value::as_object_mut) {
        owner.remove("executable");
        owner.remove("ahap_script");
    }
    let mut canonical = String::new();
    write_canonical(&value, &mut canonical);
    Ok(Sha256::digest(canonical.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

fn write_canonical(value: &Value, out: &mut String) {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (index, key) in keys.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String((*key).clone()).to_string());
                out.push(':');
                write_canonical(&map[*key], out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = r#"{"database":"/d/state.db","gate":"/d/gate","generation":"g1",
        "owner":{"kind":"chatgpt","principal":"p","node":"n","instance":"a",
                 "executable":"/usr/bin/python3","ahap_script":"/s/v1.py","ahap_env":{"X":"1"}}}"#;

    #[test]
    fn table() {
        let cases: Vec<(&str, String, Result<bool, &'static str>)> = vec![
            ("identical", BASE.into(), Ok(true)),
            (
                "executable only",
                BASE.replace("/usr/bin/python3", "/usr/bin/python4"),
                Ok(true),
            ),
            ("script only", BASE.replace("/s/v1.py", "/s/v2.py"), Ok(true)),
            ("key order and spacing", r#"{"owner":{"instance":"a","node":"n","principal":"p","kind":"chatgpt","ahap_env":{"X":"1"},"ahap_script":"/s/v1.py","executable":"/usr/bin/python3"},"generation":"g1","gate":"/d/gate","database":"/d/state.db"}"#.into(), Ok(true)),
            ("env value", BASE.replace("\"X\":\"1\"", "\"X\":\"2\""), Ok(false)),
            ("generation", BASE.replace("g1", "g2"), Ok(false)),
            ("instance", BASE.replace("\"a\"", "\"b\""), Ok(false)),
            ("not json", "{".into(), Err("profile is not valid JSON")),
        ];
        let want_hash = fingerprint(BASE).unwrap();
        for (name, text, want) in cases {
            match (fingerprint(&text), want) {
                (Ok(got), Ok(same)) => assert_eq!(got == want_hash, same, "{name}"),
                (Err(got), Err(expected)) => assert_eq!(got, expected, "{name}"),
                (got, want) => panic!("{name}: got {got:?}, want {want:?}"),
            }
        }
    }
}
