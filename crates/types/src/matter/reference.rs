//! Visible, stable recovery reference. The database's matter UID remains authoritative.
use sha2::{Digest, Sha256};

const PREFIX: &str = "Stagecoach-ID: ";
const HEX: &[u8; 16] = b"0123456789abcdef";

/// A deterministic 128-bit reference avoids exposing historical mail-derived matter UIDs.
/// Resolvers must still reject collisions/duplicates rather than treating this as authorization.
pub fn token(uid: &str) -> String {
    let digest = Sha256::digest(uid.as_bytes());
    let mut out = String::with_capacity(34);
    out.push_str("m_");
    for &byte in &digest[..16] {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn split(description: &str) -> Option<(&str, &str)> {
    let trimmed = description.trim_end_matches([' ', '\t', '\r', '\n']);
    let (body, line) = trimmed.rsplit_once('\n').unwrap_or(("", trimmed));
    let reference = line.strip_prefix(PREFIX)?;
    let body = body.strip_suffix('\r').unwrap_or(body);
    if reference.len() != 34
        || !reference.starts_with("m_")
        || !reference[2..]
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    {
        return None;
    }
    // Remove only our separator, preserving all other user whitespace.
    Some((
        body.strip_suffix("\r\n")
            .or_else(|| body.strip_suffix('\n'))
            .unwrap_or(body),
        reference,
    ))
}

pub fn read(description: Option<&str>) -> Option<&str> {
    split(description?).map(|(_, reference)| reference)
}

pub fn body(description: Option<&str>) -> Option<&str> {
    description.map(|s| split(s).map_or(s, |(body, _)| body))
}

/// Add/update our footer without changing the user's body. Foreign references are conflicts.
pub fn attach(description: Option<&str>, uid: &str) -> Result<String, &'static str> {
    let reference = token(uid);
    if read(description).is_some_and(|found| found != reference) {
        return Err("to-do has another Stagecoach-ID; resolve its matter binding before writing");
    }
    let body = body(description).unwrap_or("");
    Ok(if body.is_empty() {
        format!("{PREFIX}{reference}")
    } else {
        format!("{body}\n\n{PREFIX}{reference}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn footer_round_trip_preserves_user_text_and_is_idempotent() {
        for body in [
            "",
            "Owner notes",
            "Notes\n",
            "Notes  \n\n",
            "中文\nStagecoach-ID: not-a-reference",
        ] {
            let written = attach(Some(body), "private@example.test").unwrap();
            assert_eq!(super::body(Some(&written)), Some(body));
            assert_eq!(
                read(Some(&written)),
                Some(token("private@example.test").as_str())
            );
            assert_eq!(
                attach(Some(&written), "private@example.test").unwrap(),
                written
            );
            assert!(!written.contains("private@example.test"));
            assert!(attach(Some(&written), "other").is_err());
        }
    }
    #[test]
    fn only_a_valid_final_line_is_a_reference() {
        let footer = attach(None, "a").unwrap();
        assert_eq!(
            read(Some(&format!("Notes\r\n\r\n{footer}\r\n"))),
            Some(token("a").as_str())
        );
        assert_eq!(
            body(Some(&format!("Notes\r\n\r\n{footer}\r\n"))),
            Some("Notes")
        );
        assert!(read(Some(&format!("{footer}\nmore notes"))).is_none());
    }
    #[test]
    fn token_encodes_exact_34_byte_lowercase_hex() {
        // Known SHA-256 prefixes (first 16 bytes) for standard test vectors.
        assert_eq!(token(""), "m_e3b0c44298fc1c149afbf4c8996fb924");
        assert_eq!(token("abc"), "m_ba7816bf8f01cfea414140de5dae2223");

        for uid in ["", "abc", "private@example.test", "matter-0001"] {
            let encoded = token(uid);
            assert_eq!(encoded.len(), 34);
            assert_eq!(encoded.capacity(), 34);
            assert!(encoded.starts_with("m_"));
            assert!(encoded[2..]
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
        }
    }
}
