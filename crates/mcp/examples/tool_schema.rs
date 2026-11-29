fn main() {
    let catalog = stagecoach_mcp::registry::list_tools();
    println!("{}", serde_json::to_string_pretty(&catalog).unwrap());
}
