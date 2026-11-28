use serde_json::{json, Value};
use std::{fs, io::ErrorKind, path::Path, process::Command};

fn build(out: &Path, url: &str) -> std::process::Output {
    Command::new(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/build-plugin.sh"))
        .arg(url)
        .arg(out)
        .output()
        .unwrap()
}

#[test]
fn package_manifests_resolve_for_both_hosts() {
    let temp = tempfile::tempdir().unwrap();
    let out = temp.path().join("stagecoach package");
    let url = "https://fixture.invalid/calendar%20and%20mail/mcp";
    let built = build(&out, url);
    assert!(built.status.success(), "{:?}", built);
    let manifest = |name: &str| -> Value {
        serde_json::from_slice(&fs::read(out.join(name)).unwrap()).unwrap()
    };
    assert_eq!(
        fs::read_to_string(out.join("LICENSE")).unwrap(),
        include_str!("../../../LICENSE")
    );
    let portable = manifest("plugin.json");
    assert_eq!(
        portable["$schema"],
        "https://agent-plugins.org/schemas/1.0.0/plugin.schema.json"
    );
    let claude = manifest(".claude-plugin/plugin.json");
    for plugin in [&portable, &claude] {
        assert_eq!(plugin["name"], "stagecoach");
        assert_eq!(plugin["license"], "AGPL-3.0-or-later");
        assert_eq!(plugin["author"]["name"], "Stagecoach");
        assert!(out
            .join("skills")
            .join(plugin["name"].as_str().unwrap())
            .join("SKILL.md")
            .is_file());
    }
    for (file, transport) in [("mcp.json", "streamable-http"), (".mcp.json", "http")] {
        assert_eq!(
            manifest(file)["mcpServers"],
            json!({"stagecoach":{"type":transport,"url":url}})
        );
    }
    let agents = manifest(".agents/plugins/marketplace.json");
    let market = manifest(".claude-plugin/marketplace.json");
    assert_eq!(market["owner"]["name"], "Stagecoach");
    for m in [&agents, &market] {
        assert_eq!(m["plugins"].as_array().unwrap().len(), 1);
        assert_eq!(m["plugins"][0]["name"], "stagecoach");
    }
    assert_eq!(
        agents["plugins"][0]["source"],
        json!({"source":"local","path":"./"})
    );
    assert_eq!(market["plugins"][0]["source"], "./");
    assert!(out
        .join(agents["plugins"][0]["source"]["path"].as_str().unwrap())
        .join("plugin.json")
        .is_file());
    assert!(out
        .join(market["plugins"][0]["source"].as_str().unwrap())
        .join(".claude-plugin/plugin.json")
        .is_file());

    match Command::new("claude")
        .args(["plugin", "validate"])
        .arg(&out)
        .env("CLAUDE_CONFIG_DIR", temp.path().join("config"))
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .output()
    {
        Ok(result) => assert!(result.status.success(), "{result:?}"),
        Err(error) if error.kind() == ErrorKind::NotFound => (),
        Err(error) => panic!("could not run claude plugin validate: {error}"),
    }
}

#[test]
fn builder_preserves_existing_files_and_rejects_embedded_credentials() {
    let temp = tempfile::tempdir().unwrap();
    let out = temp.path().join("package");
    assert!(!build(&out, "https://user@fixture.invalid/mcp")
        .status
        .success());
    assert!(!out.exists());
    for url in [
        "https://fixture.invalid/mcp?access_token=review-sentinel",
        "https://fixture.invalid/mcp?view=calendar",
        "https://fixture.invalid/mcp#token=review-sentinel",
    ] {
        assert!(!build(&out, url).status.success(), "{url}");
        assert!(!out.exists(), "{url}");
    }
    fs::create_dir(&out).unwrap();
    fs::write(out.join("plugin.json"), "original").unwrap();
    assert!(!build(&out, "https://fixture.invalid/mcp").status.success());
    assert_eq!(
        fs::read_to_string(out.join("plugin.json")).unwrap(),
        "original"
    );
}

#[test]
fn matter_guide_links_to_examples_accepted_by_act() {
    use stagecoach_mcp::registry::ActInput;
    let guide = include_str!("../../../plugin/skills/stagecoach/SKILL.md");
    assert!(guide.contains("](references/matters.md)"));
    let reference = include_str!("../../../plugin/skills/stagecoach/references/matters.md");
    let examples: Vec<ActInput> = reference
        .split("```json\n")
        .skip(1)
        .map(|block| serde_json::from_str(block.split_once("```").unwrap().0).unwrap())
        .collect();
    assert!(matches!(
        examples.as_slice(),
        [
            ActInput::AnswerMatter { .. },
            ActInput::CompleteTodo { .. },
            ActInput::Undo { .. }
        ]
    ));
}
