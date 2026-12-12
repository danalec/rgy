// The retrieval index's own code, so the structured queries have
// something to ask about.

use std::collections::HashMap;

fn load_config() -> u8 {
    let mut map: HashMap<String, u8> = HashMap::new();
    map.insert("retries".to_string(), 3);
    map.len() as u8
}

fn handle_request(path: &str) -> u8 {
    let config = load_config();
    if path.is_empty() {
        return config;
    }
    config + 1
}

pub fn main() {
    let _ = handle_request("crates/core/src/lib.rs");
}
