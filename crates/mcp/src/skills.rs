use rmcp::model::{Resource, Skill, SkillFrontmatter, SkillResource, SkillResources};

pub const MIME: &str = "text/markdown";

struct File {
    path: &'static str,
    uri: &'static str,
    text: &'static str,
}

macro_rules! file {
    ($path:literal) => {
        File {
            path: $path,
            uri: concat!("skill://stagecoach/", $path),
            text: include_str!(concat!("../../../plugin/skills/stagecoach/", $path)),
        }
    };
}

const ENTRY: File = file!("SKILL.md");
const FILES: &[File] = &[
    ENTRY,
    file!("references/cli.md"),
    file!("references/matters.md"),
];

pub fn manifest() -> Skill {
    // The embedded guide uses single-line, plain-text frontmatter fields.
    let header = ENTRY.text.split("---\n").nth(1).expect("SKILL.md header");
    let fields: serde_json::Map<_, _> = header
        .lines()
        .map(|line| {
            let (key, value) = line.split_once(": ").expect("SKILL.md frontmatter field");
            (key.to_owned(), value.into())
        })
        .collect();
    let frontmatter: SkillFrontmatter =
        serde_json::from_value(fields.into()).expect("SKILL.md name and description");
    let files = FILES
        .iter()
        .map(|file| SkillResource::from_bytes(file.uri, file.text.as_bytes()))
        .collect();
    Skill::new(ENTRY.uri, frontmatter, SkillResources::Files(files))
}

pub fn resources() -> impl Iterator<Item = Resource> {
    FILES
        .iter()
        .map(|file| Resource::new(file.uri, file.path).with_mime_type(MIME))
}

pub fn read(uri: &str) -> Option<&'static str> {
    FILES
        .iter()
        .find(|file| file.uri == uri)
        .map(|file| file.text)
}
