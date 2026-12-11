use regex::Regex;

/// Match the configured identity in Outlook and reply-attribution lines. A dotted
/// personal local part also supplies the display name used in name-only quotations.
pub fn quotes_owner(body: &str, addresses: &[String]) -> bool {
    static ADDRESS: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r"(?i)[a-z0-9.!#$%&'*+/=?^_`{|}~-]+@[a-z0-9-]+(?:\.[a-z0-9-]+)*").unwrap()
    });
    let mut names = Vec::new();
    for address in addresses {
        let Some((local, _)) = address.split_once('@') else {
            continue;
        };
        names.push(regex::escape(address));
        let words: Vec<_> = local.split(['.', '_']).collect();
        if words.len() >= 2
            && words
                .iter()
                .all(|w| !w.is_empty() && w.chars().all(char::is_alphabetic))
        {
            names.push(
                words
                    .iter()
                    .map(|w| regex::escape(w))
                    .collect::<Vec<_>>()
                    .join(r"\s+"),
            );
        }
    }
    if names.is_empty() {
        return false;
    }
    let who = names.join("|");
    let attribution = Regex::new(&format!(r#"(?i)(?:^[>\s]*(?:from|发件人|寄件者)\s*[:：].*?\b(?:{who})\b|(?:^|[\s<])(?:{who})>?(?:\s*<[^>]+>)?\s*(?:wrote|写道)|\bon\s.{{4,120}}\b(?:{who})\b.{{0,80}}\bwrote)"#)).unwrap();
    body.lines().any(|line| {
        let mut numeric = false;
        let masked = ADDRESS.replace_all(line, |c: &regex::Captures| {
            if addresses.iter().any(|a| a.eq_ignore_ascii_case(&c[0])) {
                numeric |= c[0]
                    .split_once('@')
                    .is_some_and(|(local, _)| local.bytes().all(|b| b.is_ascii_digit()));
                c[0].to_owned()
            } else {
                String::from("[other mailbox]")
            }
        });
        numeric || attribution.is_match(&masked)
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    /// A configured address is recognised whole, in either language, by its display name; a
    /// look-alike local part, a forged domain or a bare body mention is not the owner.
    #[test]
    fn owner_attribution_matches_whole_addresses_and_display_names_only() {
        for (owners, quoted, other) in [
            (
                ["12345@student.example.test", "lee.chen@example.test"].as_slice(),
                ["> 12345@student.example.test"].as_slice(),
                [
                    "> x12345@student.example.test",
                    "From: outsider.lee.chen@example.test",
                    "From: owner_address",
                    "On Thursday, lee.chen@example.test.other.invalid wrote:",
                ]
                .as_slice(),
            ),
            (
                ["lee.chen@example.test", "alias@example.test"].as_slice(),
                [
                    "On Friday, Lee Chen wrote:",
                    "> 寄件者：Lee Chen",
                    "发件人： Lee Chen <alias@example.test>",
                    "Lee Chen <alias@example.test> 写道：",
                    "On Friday, <ALIAS@example.test> wrote:",
                ]
                .as_slice(),
                [
                    "Forward these notes to alias@example.test",
                    "From: Other <fakealias@example.test>",
                ]
                .as_slice(),
            ),
        ] {
            let owners: Vec<String> = owners.iter().map(|s| s.to_string()).collect();
            for line in quoted {
                assert!(quotes_owner(line, &owners), "{line}");
            }
            for line in other {
                assert!(!quotes_owner(line, &owners), "{line}");
            }
        }
    }
}
