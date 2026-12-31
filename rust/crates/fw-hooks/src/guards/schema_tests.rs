use super::{names, BRANCHES, COMMANDS, PATHS};
use serde_json::Value;

#[test]
fn guard_tool_names_match_the_example_schema() {
    let schema: Value =
        serde_json::from_str(include_str!("../../../../../examples/hooks/schema.json")).unwrap();
    let modules = &schema["properties"]["modules"]["properties"];
    let limit = format!("mcp_{}", "a".repeat(96));
    let too_long = format!("{limit}b");
    for module in [COMMANDS, BRANCHES, PATHS] {
        let properties = &modules[module]["properties"];
        let owner = if module == BRANCHES {
            properties
        } else {
            &properties["rules"]["items"]["properties"]
        };
        let pattern = owner["tools"]["items"]["pattern"].as_str().unwrap();
        let re = regex::Regex::new(pattern).unwrap();
        for (name, valid) in [
            ("Bash", true),
            ("mcp__a.b-c__read_file", true),
            ("McP_a.b-c_read.file", true),
            (&limit, true),
            (&too_long, false),
            ("ordinary.name", false),
            ("ordinary-name", false),
            ("mcp__a/b__c", false),
        ] {
            assert_eq!(re.is_match(name), valid, "{module} schema: {name}");
            assert_eq!(
                names(&serde_json::json!([name]), false).is_ok(),
                valid,
                "{name}"
            );
        }
    }
}
