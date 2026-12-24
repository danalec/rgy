// SPDX-License-Identifier: AGPL-3.0-only

//! The installed models, and the consent to install one.
//!
//! The design's §11 lists `rgy model install <id>` as "explicit-consent
//! download, SHA-256 verified", and §14.1 is blunter: "Explicit consent
//! for external services. Any external call — model download, optional
//! multi-machine sync, agent integration — requires an interactive
//! `rgy --allow-network …` / config flag with a printed scope;
//! deny-by-default, never implied by a search query."
//!
//! So the consent is a THING, not a yes/no: it names the model, its
//! digest, its size and where the bytes come from, and the reader decides.
//! And the install is refused unless the bytes hash to the digest the
//! consent covers — the consent is for a SPECIFIC file, not for "a model
//! called X".
//!
//! The store is a plain text file, one model per line: the id, the
//! dimension, the digest and the path. It is readable by the reader, and
//! it is not a secret.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// One installed model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    /// The model's id.
    pub id: String,
    /// The dimension of the vectors it produces.
    pub dim: u16,
    /// The SHA-256 of the bytes, in lowercase hex.
    pub digest: String,
    /// Where the bytes live.
    pub path: String,
}

/// The models the reader has installed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Models {
    models: Vec<Installed>,
}

impl Models {
    /// The store's contents.
    pub fn new(models: Vec<Installed>) -> Self {
        Self { models }
    }

    /// The installed models, in the order they were installed.
    pub fn list(&self) -> &[Installed] {
        &self.models
    }

    /// The model with this id.
    pub fn get(&self, id: &str) -> Option<&Installed> {
        self.models.iter().find(|m| m.id == id)
    }

    /// Install a model, replacing any earlier one with the same id.
    ///
    /// The replacement is an explicit update, not an automatic one: it
    /// happened because the reader asked for that model and consented to
    /// that digest.
    pub fn install(&mut self, model: Installed) {
        self.models.retain(|m| m.id != model.id);
        self.models.push(model);
    }

    /// Remove a model, and say whether there was one.
    pub fn remove(&mut self, id: &str) -> bool {
        let before = self.models.len();
        self.models.retain(|m| m.id != id);
        self.models.len() != before
    }

    /// The store as text.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        for model in &self.models {
            out.push_str(&model.id);
            out.push('\t');
            out.push_str(&model.dim.to_string());
            out.push('\t');
            out.push_str(&model.digest);
            out.push('\t');
            out.push_str(&model.path);
            out.push('\n');
        }
        out
    }

    /// Read a store from text.
    ///
    /// A line that is not a record is SKIPPED, not fatal: a store with a
    /// bad line in it still holds the other models, and throwing them away
    /// over one bad line is the wrong trade.
    pub fn from_text(text: &str) -> Self {
        let mut models = Vec::new();
        for line in text.lines() {
            if line.is_empty() {
                continue;
            }
            let mut parts = line.split('\t');
            let (Some(id), Some(dim), Some(digest), Some(path)) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            let Ok(dim) = dim.parse::<u16>() else {
                continue;
            };
            models.push(Installed {
                id: String::from(id),
                dim,
                digest: String::from(digest),
                path: String::from(path),
            });
        }
        Self { models }
    }
}

/// What a consent says, so the reader can see it before agreeing.
///
/// The scope is printed and the consent is for THAT scope: the model, the
/// digest, the size and where the bytes come from. A consent for one
/// digest is not a consent for another.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scope {
    /// The model's id.
    pub id: String,
    /// The SHA-256 the bytes must have.
    pub digest: String,
    /// How many bytes the model is.
    pub bytes: u64,
    /// Where the bytes come from.
    pub source: String,
}

impl Scope {
    /// The scope, as the reader sees it.
    pub fn describe(&self) -> String {
        let mut out = String::new();
        out.push_str("the model ");
        out.push_str(&self.id);
        out.push_str(" will be installed\n");
        out.push_str("  from:  ");
        out.push_str(&self.source);
        out.push('\n');
        out.push_str("  bytes: ");
        out.push_str(&self.bytes.to_string());
        out.push('\n');
        out.push_str("  sha256: ");
        out.push_str(&self.digest);
        out.push('\n');
        out
    }
}

/// The lowercase hex of a digest.
pub fn hex(digest: &[u8]) -> String {
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push(char::from_digit((byte >> 4) as u32, 16).unwrap_or('0'));
        out.push(char::from_digit((byte & 0x0f) as u32, 16).unwrap_or('0'));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn model(id: &str) -> Installed {
        Installed {
            id: String::from(id),
            dim: 384,
            digest: String::from("abc123"),
            path: String::from("/models/abc.onnx"),
        }
    }

    #[test]
    fn the_store_round_trips() {
        let mut models = Models::new(Vec::new());
        models.install(model("a"));
        models.install(model("b"));
        let text = models.to_text();
        let read = Models::from_text(&text);
        assert_eq!(read.list().len(), 2);
        assert_eq!(read.get("a").map(|m| m.dim), Some(384));
        assert_eq!(read.get("a").map(|m| m.digest.as_str()), Some("abc123"));
    }

    #[test]
    fn installing_again_replaces_the_earlier_one() {
        let mut models = Models::new(Vec::new());
        models.install(model("a"));
        let mut second = model("a");
        second.dim = 768;
        models.install(second);
        assert_eq!(models.list().len(), 1);
        assert_eq!(models.get("a").map(|m| m.dim), Some(768));
    }

    #[test]
    fn removing_says_whether_there_was_one() {
        let mut models = Models::new(vec![model("a")]);
        assert!(models.remove("a"));
        assert!(!models.remove("a"));
    }

    #[test]
    fn a_bad_line_is_skipped_and_the_rest_survive() {
        let text = "a\t384\tabc\t/x\nthis is not a record\nb\t768\tdef\t/y\n";
        let models = Models::from_text(text);
        assert_eq!(models.list().len(), 2);
        assert!(models.get("b").is_some());
    }

    #[test]
    fn the_scope_names_what_will_happen() {
        let scope = Scope {
            id: String::from("rgy-mini"),
            digest: String::from("deadbeef"),
            bytes: 1024,
            source: String::from("https://example.invalid/model.onnx"),
        };
        let text = scope.describe();
        assert!(text.contains("rgy-mini"), "got {text}");
        assert!(text.contains("deadbeef"), "got {text}");
        assert!(text.contains("1024"), "got {text}");
    }

    #[test]
    fn the_hex_is_lowercase_and_complete() {
        let digest = [0x00u8, 0x0f, 0xff, 0xa5];
        assert_eq!(hex(&digest), "000fffa5");
        // A full digest is sixty-four characters.
        assert_eq!(hex(&[0u8; 32]).len(), 64);
    }
}
