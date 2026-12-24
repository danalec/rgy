// The application that uses the library.

use mylib::load_config;

fn main() {
    let retries = load_config();
    let _ = retries;
}
