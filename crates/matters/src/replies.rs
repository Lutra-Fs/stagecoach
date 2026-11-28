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
    #[test]
    fn standalone_student_alias_and_complete_attribution_addresses() {
        let owners = [
            "12345@student.example.test".into(),
            "lee.chen@example.test".into(),
        ];
        assert!(quotes_owner("> 12345@student.example.test", &owners));
        for other in [
            "> x12345@student.example.test",
            "From: outsider.lee.chen@example.test",
            "From: owner_address",
            "On Thursday, lee.chen@example.test.other.invalid wrote:",
        ] {
            assert!(!quotes_owner(other, &owners), "{other}");
        }
    }
    #[test]
    fn multilingual_attribution_uses_configured_owner_only() {
        let owners = ["lee.chen@example.test".into(), "alias@example.test".into()];
        for line in [
            "On Friday, Lee Chen wrote:",
            "> 寄件者：Lee Chen",
            "发件人： Lee Chen <alias@example.test>",
            "Lee Chen <alias@example.test> 写道：",
            "On Friday, <ALIAS@example.test> wrote:",
        ] {
            assert!(quotes_owner(line, &owners), "{line}");
        }
        assert!(!quotes_owner(
            "Forward these notes to alias@example.test",
            &owners
        ));
        assert!(!quotes_owner(
            "From: Other <fakealias@example.test>",
            &owners
        ));
    }
}
