//! The gateway's encoding: base64 keys and values, numbers as strings, and the byte rules for
//! ranges and key groups.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use dbconn::DbError;
use serde_json::Value;

pub fn enc(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

pub fn dec(text: &str) -> Result<Vec<u8>, DbError> {
    STANDARD
        .decode(text)
        .map_err(|_| DbError::new("the server sent a key or value that is not base64"))
}

/// The exclusive end of the range of keys that start with `prefix`: the prefix with its last
/// byte incremented, dropping trailing `0xFF` bytes first (`"a/"` → `"a0"`, `[a, FF]` → `"b"`).
/// A prefix of nothing but `0xFF` bytes (or none) has no such end, and etcd spells "to the end of
/// the keyspace" as a single zero byte.
pub fn range_end(prefix: &[u8]) -> Vec<u8> {
    let mut end = prefix.to_vec();
    while let Some(last) = end.last_mut() {
        if *last < 0xFF {
            *last += 1;
            return end;
        }
        end.pop();
    }
    vec![0]
}

/// The start key and end of "every key that starts with `prefix`".
pub fn prefix_range(prefix: &[u8]) -> (Vec<u8>, Vec<u8>) {
    if prefix.is_empty() {
        (vec![0], vec![0])
    } else {
        (prefix.to_vec(), range_end(prefix))
    }
}

/// Text when the bytes are UTF-8, otherwise `0x…` hex.
pub fn display(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_string(),
        Err(_) => {
            let mut out = String::with_capacity(2 + bytes.len() * 2);
            out.push_str("0x");
            for b in bytes {
                out.push_str(&format!("{b:02x}"));
            }
            out
        }
    }
}

/// The group a key belongs to: everything up to and including the first `/` after any leading
/// slashes (`/registry/pods/x` → `/registry/`, `a/b` → `a/`). `None` — the `(root)` group —
/// for a key with no such slash, and for one whose group would not be UTF-8.
pub fn group_of(key: &[u8]) -> Option<&[u8]> {
    let start = key.iter().take_while(|b| **b == b'/').count();
    let at = key[start..].iter().position(|b| *b == b'/')? + start;
    let group = &key[..=at];
    std::str::from_utf8(group).ok().map(|_| group)
}

/// A 64-bit field. The gateway sends them as strings and omits zeros altogether.
pub fn num(value: &Value, field: &str) -> i64 {
    match value.get(field) {
        Some(Value::String(s)) => s.parse().unwrap_or(0),
        Some(v) => v.as_i64().unwrap_or(0),
        None => 0,
    }
}

pub fn header_revision(response: &Value) -> i64 {
    response.get("header").map_or(0, |h| num(h, "revision"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kv {
    pub key: Vec<u8>,
    pub value: Vec<u8>,
    pub version: i64,
    pub create_revision: i64,
    pub mod_revision: i64,
    pub lease: i64,
}

pub fn parse_kv(value: &Value) -> Result<Kv, DbError> {
    let bytes = |field: &str| match value.get(field).and_then(Value::as_str) {
        Some(text) => dec(text),
        None => Ok(Vec::new()),
    };
    Ok(Kv {
        key: bytes("key")?,
        value: bytes("value")?,
        version: num(value, "version"),
        create_revision: num(value, "create_revision"),
        mod_revision: num(value, "mod_revision"),
        lease: num(value, "lease"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_prefix_ends_at_its_last_byte_incremented() {
        assert_eq!(range_end(b"a/"), b"a0");
        assert_eq!(range_end(b"/registry/"), b"/registry0");
    }

    #[test]
    fn a_carry_drops_the_trailing_ff_bytes() {
        assert_eq!(range_end(&[b'a', 0xFF]), b"b");
        assert_eq!(range_end(&[b'a', 0xFF, 0xFF]), b"b");
        assert_eq!(range_end(&[0x00, 0xFF]), vec![0x01]);
    }

    #[test]
    fn nothing_to_increment_means_the_end_of_the_keyspace() {
        assert_eq!(range_end(&[]), vec![0]);
        assert_eq!(range_end(&[0xFF, 0xFF]), vec![0]);
        assert_eq!(prefix_range(b""), (vec![0], vec![0]));
        assert_eq!(prefix_range(b"a/"), (b"a/".to_vec(), b"a0".to_vec()));
    }

    #[test]
    fn base64_round_trips_any_bytes() {
        let all: Vec<u8> = (0..=255).collect();
        assert_eq!(dec(&enc(&all)).unwrap(), all);
        assert_eq!(enc(b"a"), "YQ==");
        assert!(dec("not base64!").is_err());
    }

    #[test]
    fn bytes_that_are_not_text_are_shown_as_hex() {
        assert_eq!(display("héllo".as_bytes()), "héllo");
        assert_eq!(display(&[0xFF, 0x00, 0x1a]), "0xff001a");
    }

    #[test]
    fn a_key_belongs_to_the_group_of_its_first_path_segment() {
        assert_eq!(group_of(b"/registry/pods/x"), Some(&b"/registry/"[..]));
        assert_eq!(group_of(b"a/b"), Some(&b"a/"[..]));
        assert_eq!(group_of(b"a/b/c"), Some(&b"a/"[..]));
        assert_eq!(group_of(b"//a/b"), Some(&b"//a/"[..]));
    }

    #[test]
    fn a_key_with_no_slash_after_its_first_segment_is_in_root() {
        assert_eq!(group_of(b"plain"), None);
        assert_eq!(group_of(b"/plain"), None);
        assert_eq!(group_of(b"/"), None);
        assert_eq!(group_of(b""), None);
        // a group that is not text cannot be named, so the key is root's
        assert_eq!(group_of(&[0xFF, b'/', b'x']), None);
    }

    #[test]
    fn the_gateways_omitted_zeros_and_string_numbers_both_read() {
        let v: Value = serde_json::json!({"a": "42", "b": 7});
        assert_eq!(num(&v, "a"), 42);
        assert_eq!(num(&v, "b"), 7);
        assert_eq!(num(&v, "missing"), 0);
        let kv = parse_kv(&serde_json::json!({"key": "YQ==", "mod_revision": "9"})).unwrap();
        assert_eq!(
            (kv.key, kv.value, kv.mod_revision, kv.lease),
            (b"a".to_vec(), vec![], 9, 0)
        );
    }
}
