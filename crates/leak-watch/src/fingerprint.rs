//! Fingerprints of secrets: enough to recognise a secret in a text, not enough to restore it.
//!
//! A cheap keyed rolling hash (32 bits) picks candidates, a keyed SHA-256 confirms them.
//! A short or simple password could be guessed from its fingerprint, so it gets none.

use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::collections::{BTreeMap, BTreeSet, HashMap};

const SHORTEST: usize = 10;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Item {
    pub name: String,
    pub len: usize,
    pub roll: u32,
    pub mac: String,
    /// Tells two values of the same name apart: a replaced key that leaks again is a new leak.
    #[serde(default)]
    pub version: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Fingerprints {
    pub key: String,
    pub items: Vec<Item>,
    /// Names of secrets that are too simple to fingerprint.
    pub too_simple: Vec<String>,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn mac(key: &str, data: &[u8]) -> String {
    let mut m = Hmac::<Sha256>::new_from_slice(key.as_bytes()).expect("any key length");
    m.update(data);
    hex(&m.finalize().into_bytes())
}

/// The multiplier of the rolling hash: odd and derived from the key.
fn base(key: &str) -> u64 {
    u64::from_str_radix(&mac(key, b"rolling base")[..16], 16).expect("hex") | 1
}

fn step(hash: u64, base: u64, byte: u8) -> u64 {
    hash.wrapping_mul(base).wrapping_add(u64::from(byte) + 1)
}

fn top(hash: u64) -> u32 {
    (hash >> 32) as u32
}

pub fn strong(value: &str) -> bool {
    let has = |f: fn(char) -> bool| usize::from(value.chars().any(f));
    let classes = has(|c| c.is_ascii_lowercase())
        + has(|c| c.is_ascii_uppercase())
        + has(|c| c.is_ascii_digit())
        + has(|c| !c.is_ascii_alphanumeric());
    let distinct = value.chars().collect::<BTreeSet<_>>().len();
    let address = !value.contains(char::is_whitespace)
        && (value.starts_with("http://") || value.starts_with("https://") || value.split_once('@').is_some_and(|(a, d)| !a.is_empty() && !a.contains(':') && d.contains('.') && d.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')));
    !address && distinct >= 6 && ((value.len() >= 16 && classes >= 2) || (value.len() >= SHORTEST && classes >= 3))
}

/// The value itself and the parts of a JSON, env-file or multi-line value.
pub fn parts(value: &str) -> Vec<String> {
    fn walk(v: &serde_json::Value, out: &mut Vec<String>) {
        match v {
            serde_json::Value::String(s) => out.push(s.trim().into()),
            serde_json::Value::Array(a) => a.iter().for_each(|x| walk(x, out)),
            serde_json::Value::Object(o) => o.values().for_each(|x| walk(x, out)),
            _ => {}
        }
    }
    let mut out = vec![value.trim().to_string()];
    match serde_json::from_str::<serde_json::Value>(value) {
        Ok(json) => walk(&json, &mut out),
        Err(_) if value.trim().contains('\n') => {
            for line in value.lines() {
                out.push(line.trim().into());
                if let Some((_, v)) = line.split_once('=') {
                    out.push(v.trim().trim_matches(['"', '\'']).into());
                }
            }
        }
        Err(_) => {}
    }
    let mut seen = BTreeSet::new();
    out.retain(|p| !p.is_empty() && !p.contains('\n') && seen.insert(p.clone()));
    out
}

fn base64(data: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let n = (u32::from(chunk[0]) << 16) | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8) | u32::from(*chunk.get(2).unwrap_or(&0));
        for i in 0..=chunk.len() {
            out.push(ABC[(n >> (18 - 6 * i)) as usize & 63] as char);
        }
    }
    out
}

/// How a secret may be written in a file: as is, URL- or JSON-escaped, or inside base64 at any alignment.
pub fn spellings(value: &str) -> BTreeSet<Vec<u8>> {
    let mut out = BTreeSet::from([value.as_bytes().to_vec()]);
    let url: String = value
        .bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect();
    out.insert(url.into_bytes());
    let json = serde_json::to_string(value).expect("a string");
    out.insert(json[1..json.len() - 1].as_bytes().to_vec());
    for pad in 0..3 {
        let shifted = [vec![0; pad], value.as_bytes().to_vec()].concat();
        let text = base64(&shifted);
        // Drop the characters that also depend on the neighbours of the secret.
        let end = shifted.len() / 3 * 4;
        out.insert(text.as_bytes()[[0, 2, 3][pad]..end].to_vec());
    }
    out
}

pub fn make(secrets: &BTreeMap<String, String>, key: &str) -> Fingerprints {
    let base = base(key);
    let mut out = Fingerprints { key: key.into(), ..Default::default() };
    for (name, value) in secrets {
        let version = mac(key, value.as_bytes())[..12].to_string();
        let strong: Vec<_> = parts(value).into_iter().filter(|p| strong(p)).collect();
        if strong.is_empty() {
            out.too_simple.push(name.clone());
        }
        for text in strong.iter().flat_map(|p| spellings(p)).filter(|s| s.len() >= SHORTEST) {
            out.items.push(Item { name: name.clone(), len: text.len(), roll: top(text.iter().fold(0, |h, b| step(h, base, *b))), mac: mac(key, &text), version: version.clone() });
        }
    }
    out
}

pub struct Matcher<'a> {
    prints: &'a Fingerprints,
    base: u64,
    /// length -> (base^length, candidates by rolling hash)
    by_len: BTreeMap<usize, (u64, HashMap<u32, Vec<usize>>)>,
}

impl<'a> Matcher<'a> {
    pub fn new(prints: &'a Fingerprints) -> Self {
        let base = base(&prints.key);
        let mut by_len: BTreeMap<usize, (u64, HashMap<u32, Vec<usize>>)> = BTreeMap::new();
        for (i, item) in prints.items.iter().enumerate() {
            let entry = by_len.entry(item.len).or_insert_with(|| (base.wrapping_pow(item.len as u32), HashMap::new()));
            entry.1.entry(item.roll).or_default().push(i);
        }
        Self { prints, base, by_len }
    }

    /// Name and version of each secret present in the text.
    pub fn find(&self, text: &[u8]) -> BTreeSet<(String, String)> {
        let mut found = BTreeSet::new();
        for (&len, (power, wanted)) in &self.by_len {
            let mut hash = 0u64;
            for (i, &byte) in text.iter().enumerate() {
                hash = step(hash, self.base, byte);
                if i >= len {
                    hash = hash.wrapping_sub(power.wrapping_mul(u64::from(text[i - len]) + 1));
                }
                if i + 1 >= len {
                    if let Some(items) = wanted.get(&top(hash)) {
                        let window = mac(&self.prints.key, &text[i + 1 - len..=i]);
                        found.extend(items.iter().map(|&n| &self.prints.items[n]).filter(|x| x.mac == window).map(|x| (x.name.clone(), x.version.clone())));
                    }
                }
            }
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: &str = "Zx9-fake/TOKEN_4417abQ";

    fn prints(pairs: &[(&str, &str)]) -> Fingerprints {
        make(&pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(), "test key")
    }

    fn names(m: &Matcher, text: &str) -> Vec<String> {
        m.find(text.as_bytes()).into_iter().map(|(name, _)| name).collect()
    }

    #[test]
    fn finds_a_secret_anywhere_in_a_text() {
        let p = prints(&[("tok", S), ("other", "Never_present_991x")]);
        let m = Matcher::new(&p);
        for text in [S.to_string(), format!("k={S}\n"), format!("{}{S}", "я".repeat(500)), format!("{S}{S}")] {
            assert_eq!(names(&m, &text), ["tok"]);
        }
        assert!(m.find(&S.as_bytes()[1..]).is_empty() && m.find(b"").is_empty());
    }

    #[test]
    fn a_replaced_value_has_another_version() {
        let version = |value: &str| Matcher::new(&prints(&[("tok", value)])).find(value.as_bytes()).pop_first().unwrap().1;
        assert_eq!(version(S), version(S));
        assert_ne!(version(S), version("Qq7-second-Secret_55"));
    }

    #[test]
    fn finds_escaped_and_base64_spellings_at_any_alignment() {
        let p = prints(&[("tok", S)]);
        let m = Matcher::new(&p);
        assert!(!m.find(b"u=Zx9-fake%2FTOKEN_4417abQ&x").is_empty());
        for before in 0..6 {
            for after in 0..4 {
                let text = base64(format!("{}{S}{}", "x".repeat(before), "y".repeat(after)).as_bytes());
                assert!(!m.find(text.as_bytes()).is_empty(), "{before} {after}");
            }
        }
    }

    #[test]
    fn the_file_holds_no_secret_and_names_simple_ones() {
        let p = prints(&[("tok", S), ("pin", "12345678"), ("mail", "someone.Long1@example.com"), ("site", "https://Example1.com/a-b")]);
        let file = serde_json::to_string(&p).unwrap();
        assert!(!file.contains(S) && !file.contains("12345678"));
        assert_eq!(p.too_simple, ["mail", "pin", "site"]);
    }

    #[test]
    fn parts_of_structured_values_are_secrets_too() {
        let p = prints(&[("json", &format!("{{\"a\":[\"{S}\"]}}")), ("env", "A=1\nTOKEN='Qq7-second-Secret_55'")]);
        let m = Matcher::new(&p);
        assert_eq!(m.find(format!("{S} Qq7-second-Secret_55").as_bytes()).len(), 2);
    }
}
