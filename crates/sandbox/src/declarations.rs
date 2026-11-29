use crate::valid_name;
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Clone)]
pub struct Declaration {
    pub name: String,
    pub input: Value,
    pub output: Value,
    pub description: String,
}

/// Deterministic ambient declarations. Rejects invalid paths and function/namespace collisions.
pub fn declarations(entries: &[Declaration]) -> Result<String, String> {
    #[derive(Default)]
    struct Node<'a> {
        entry: Option<&'a Declaration>,
        children: BTreeMap<String, Node<'a>>,
    }
    let mut root = Node::default();
    for entry in entries {
        if !valid_name(&entry.name) || entry.name.split('.').any(reserved) {
            return Err(format!(
                "Invalid TypeScript declaration name: {}",
                entry.name
            ));
        }
        let mut node = &mut root;
        for part in entry.name.split('.') {
            if node.entry.is_some() {
                return Err(format!("Conflicting declaration: {}", entry.name));
            }
            node = node.children.entry(part.into()).or_default();
        }
        if node.entry.is_some() || !node.children.is_empty() {
            return Err(format!(
                "Duplicate or conflicting declaration: {}",
                entry.name
            ));
        }
        node.entry = Some(entry);
    }
    fn emit(node: &Node<'_>, depth: usize, out: &mut String) {
        let indent = "  ".repeat(depth);
        for (name, child) in &node.children {
            if let Some(entry) = child.entry {
                for line in entry.description.lines() {
                    // Line comments cannot be terminated by model-supplied */ or newlines.
                    let line = line.replace(['\u{2028}', '\u{2029}'], " ");
                    out.push_str(&format!("{indent}// {line}\n"));
                }
                let prefix = if depth == 0 { "declare " } else { "" };
                out.push_str(&format!(
                    "{indent}{prefix}function {name}(input: {}): Promise<{}>;\n",
                    typescript_type(&entry.input),
                    typescript_type(&entry.output)
                ));
            } else {
                let prefix = if depth == 0 { "declare " } else { "" };
                out.push_str(&format!("{indent}{prefix}namespace {name} {{\n"));
                emit(child, depth + 1, out);
                out.push_str(&format!("{indent}}}\n"));
            }
        }
    }
    let mut output = String::new();
    emit(&root, 0, &mut output);
    Ok(output)
}

fn reserved(name: &str) -> bool {
    matches!(
        name,
        "break"
            | "case"
            | "catch"
            | "class"
            | "const"
            | "continue"
            | "debugger"
            | "default"
            | "delete"
            | "do"
            | "else"
            | "enum"
            | "export"
            | "extends"
            | "false"
            | "finally"
            | "for"
            | "function"
            | "if"
            | "import"
            | "in"
            | "instanceof"
            | "new"
            | "null"
            | "return"
            | "super"
            | "switch"
            | "this"
            | "throw"
            | "true"
            | "try"
            | "typeof"
            | "var"
            | "void"
            | "while"
            | "with"
            | "yield"
            | "let"
            | "static"
            | "implements"
            | "interface"
            | "package"
            | "private"
            | "protected"
            | "public"
            | "await"
    )
}

/// Render one standalone JSON Schema as a TypeScript type, resolving local references.
pub fn typescript_type(schema: &Value) -> String {
    schema_type(schema, schema, 0)
}

fn schema_type(schema: &Value, root: &Value, depth: usize) -> String {
    if depth > 32 {
        return "unknown".into();
    }
    let Some(object) = schema.as_object() else {
        return "unknown".into();
    };
    if ["allOf", "not", "if", "then", "else"]
        .iter()
        .any(|key| object.contains_key(*key))
    {
        return "unknown".into();
    }
    if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
        return reference
            .strip_prefix('#')
            .and_then(|p| root.pointer(p))
            .map_or_else(|| "unknown".into(), |s| schema_type(s, root, depth + 1));
    }
    if let Some(value) = schema.get("const") {
        return if value.is_array() || value.is_object() {
            "unknown".into()
        } else {
            value.to_string()
        };
    }
    if let Some(variants) = schema
        .get("oneOf")
        .or_else(|| schema.get("anyOf"))
        .and_then(Value::as_array)
    {
        if variants.is_empty() {
            return "unknown".into();
        }
        return variants
            .iter()
            .map(|v| schema_type(v, root, depth + 1))
            .collect::<Vec<_>>()
            .join(" | ");
    }
    if let Some(types) = schema.get("type").and_then(Value::as_array) {
        if types.is_empty() {
            return "unknown".into();
        }
        return types
            .iter()
            .map(|kind| {
                let mut variant = schema.clone();
                variant["type"] = kind.clone();
                schema_type(&variant, root, depth + 1)
            })
            .collect::<Vec<_>>()
            .join(" | ");
    }
    if let Some(values) = schema.get("enum").and_then(Value::as_array) {
        if values.is_empty() || values.iter().any(|v| v.is_array() || v.is_object()) {
            return "unknown".into();
        }
        return values
            .iter()
            .map(|v| v.to_string())
            .collect::<Vec<_>>()
            .join(" | ");
    }
    match schema.get("type").and_then(Value::as_str) {
        Some("string") => "string".into(),
        Some("number" | "integer") => "number".into(),
        Some("boolean") => "boolean".into(),
        Some("null") => "null".into(),
        Some("array") => format!("Array<{}>", schema_type(&schema["items"], root, depth + 1)),
        Some("object") => {
            if schema.get("patternProperties").is_some() {
                return "unknown".into();
            }
            let required = schema.get("required").and_then(Value::as_array);
            let mut fields = Vec::new();
            if let Some(properties) = schema.get("properties").and_then(Value::as_object) {
                let sorted: BTreeMap<_, _> = properties.iter().collect();
                for (name, value) in sorted {
                    let optional =
                        if required.is_some_and(|r| r.iter().any(|v| v.as_str() == Some(name))) {
                            ""
                        } else {
                            "?"
                        };
                    fields.push(format!(
                        "{}{}: {};",
                        serde_json::to_string(name).unwrap(),
                        optional,
                        schema_type(value, root, depth + 1)
                    ));
                }
            }
            if schema.get("additionalProperties") != Some(&Value::Bool(false)) {
                fields.push("[key: string]: unknown;".into());
            }
            format!("{{ {} }}", fields.join(" "))
        }
        _ => "unknown".into(),
    }
}
