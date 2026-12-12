// The server that handles a request.

use mylib::handle_request;
use std::collections::HashMap;

fn route(path: &str) -> u8 {
    let mut routes: HashMap<String, u8> = HashMap::new();
    routes.insert("/health".to_string(), 0);
    handle_request(path)
}

pub fn main() {
    let _ = route("/health");
}
