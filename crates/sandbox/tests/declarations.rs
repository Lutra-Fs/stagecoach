use serde_json::{json, Value};
use stagecoach_sandbox::{declarations, Declaration};

fn lookup(input: Value, output: Value) -> Declaration {
    Declaration {
        name: "lookup".into(),
        input,
        output,
        description: String::new(),
    }
}
#[test]
fn declaration_snapshot() {
    let entries = vec![
        Declaration {
            name: "mail.search".into(),
            description: "Search mail.\nReturns matching items.".into(),
            input: json!({"type":"object","properties":{"query":{"type":"string"},"limit":{"type":"integer"},"folders":{"type":"array","items":{"type":"string"}}},"required":["query"],"additionalProperties":false}),
            output: json!({"type":"array","items":{"type":"object","properties":{"id":{"type":"string"},"seen":{"type":"boolean"}},"required":["id","seen"],"additionalProperties":false}}),
        },
        Declaration {
            name: "calendar.events".into(),
            description: "List events.".into(),
            input: json!({"type":"null"}),
            output: json!({"enum":["busy","free",null,2,true]}),
        },
        Declaration {
            name: "mail.folders.list".into(),
            description: "Folders */ are safe.".into(),
            input: json!({"type":"object"}),
            output: json!({"oneOf":[{"type":"string"},{"type":"number"}]}),
        },
    ];
    let actual = declarations(&entries).unwrap();
    assert_eq!(actual, include_str!("fixtures/api.d.ts"));
    let mut reversed = entries;
    reversed.reverse();
    assert_eq!(declarations(&reversed).unwrap(), actual);
}
#[test]
fn schema_to_typescript_table() {
    // Each schema shape renders to exactly one of the accepted spellings; unsupported
    // shapes collapse to `unknown` rather than guessing a type.
    let tagged_union = json!({
        "$defs":{"Id":{"type":"integer"}},
        "oneOf":[
            {"type":"object","properties":{"action":{"const":"undo"},"id":{"$ref":"#/$defs/Id"}},"required":["action","id"],"additionalProperties":false},
            {"type":["string","null"]}
        ]
    });
    let unknown: &[&str] = &[
        "declare function lookup(input: unknown): Promise<number>;\n",
        "declare function lookup(input: Array<unknown>): Promise<number>;\n",
    ];
    let union: &[&str] = &[
        "declare function lookup(input: { \"action\": \"undo\"; \"id\": number; } | string | null): Promise<unknown>;\n",
    ];
    for (input, output, accepted) in [
        (json!({"$ref":"x"}), json!({"type":"number"}), unknown),
        (
            json!({"type":"array","items":[]}),
            json!({"type":"number"}),
            unknown,
        ),
        (json!({"enum":[{}]}), json!({"type":"number"}), unknown),
        (json!(true), json!({"type":"number"}), unknown),
        // A resolvable ref, a tagged union and a nullable type are readable; an
        // unresolvable ref in the output is `unknown`.
        (
            tagged_union,
            json!({"$ref":"#/$defs/Loop","$defs":{"Loop":{"$ref":"#/$defs/Loop"}}}),
            union,
        ),
    ] {
        let text = declarations(&[lookup(input, output)]).unwrap();
        assert!(accepted.contains(&text.as_str()), "{text}");
    }
}
#[test]
fn unsafe_names_duplicates_and_conflicts_are_rejected() {
    let entry = |name: &str| Declaration {
        name: name.into(),
        input: json!({}),
        output: json!({}),
        description: "".into(),
    };
    for name in ["a-b", "a.constructor", "class", "a..b", "a.default"] {
        assert!(declarations(&[entry(name)]).is_err());
    }
    assert!(declarations(&[entry("a"), entry("a")]).is_err());
    assert!(declarations(&[entry("a"), entry("a.b")]).is_err());
    assert!(declarations(&[entry("a.b"), entry("a")]).is_err());
}
#[test]
fn descriptions_and_property_names_cannot_inject_declarations() {
    let entry = Declaration {
        name: "safe".into(),
        description: "hello\u{2028}declare const bad: any;\n*/".into(),
        input: json!({"type":"object","additionalProperties":false,"properties":{"quote\"\n":{"type":"boolean"}}}),
        output: json!({}),
    };
    assert_eq!(declarations(&[entry]).unwrap(), "// hello declare const bad: any;\n// */\ndeclare function safe(input: { \"quote\\\"\\n\"?: boolean; }): Promise<unknown>;\n");
}
