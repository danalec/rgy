// SPDX-License-Identifier: AGPL-3.0-only

//! The `rgy.result.v1` result document: the JSON that `searchctl --lexical
//! --json` writes, and that the terminal UI (`rgxy`) and scripts read.
//!
//! One document per line. A document is a **result set**: the schema
//! string, how many results the set holds (`total`), and the results
//! themselves. The reader is strict about the schema and refuses
//! everything else it cannot read: a document that names another schema
//! is refused outright, because a reader that accepted an unknown schema
//! would happily show a future format's fields as today's.
//!
//! The reader is the crate's own JSON reader ([`crate::read_json`]) — the
//! same small parser the protocol uses, and not a second one. The number
//! rules are the wire's own too, and they live in the crate root: a count
//! is [`crate::count_of`], a `u64` on the wire follows the same rule as a
//! session id, a `u32` offset the same rule as a span offset. The rule
//! lives in one place so that every reader of the wire agrees about it.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt;

use crate::JsonRef;

/// The one schema this reader accepts.
///
/// The string is the contract: a document whose `schema` is anything else
/// is refused before any other field is read.
pub const RESULT_SCHEMA: &str = "rgy.result.v1";

/// One `rgy.result.v1` document: a result set.
#[derive(Debug, Clone, PartialEq)]
pub struct ResultSetV1 {
    /// The schema string, always `"rgy.result.v1"` for a parsed document.
    pub schema: String,
    /// How many results the set holds.
    pub total: usize,
    /// The results themselves.
    pub results: Vec<ResultV1>,
}

/// One result of a result set.
///
/// The `chunk` of the wire document is flattened into this struct: the
/// reader knows the chunk is one object, and a caller that wants the
/// chunk's fields does not need a second struct to ask for them.
#[derive(Debug, Clone, PartialEq)]
pub struct ResultV1 {
    /// The 1-based position of the result in the set.
    pub rank: usize,
    /// The result's id; `rgy open <id>` takes it.
    pub id: u64,
    /// The file's path. A path is bytes on this project, but over the wire
    /// it is a JSON string.
    pub path: String,
    /// The chunk's ordinal in its file.
    pub ordinal: u32,
    /// The chunk's byte offset in its file.
    pub byte_offset: u64,
    /// The chunk's length in bytes.
    pub byte_len: u64,
    /// The section the chunk was found in.
    pub section: String,
    /// The final score.
    pub score: f64,
    /// The lexical contribution to the score.
    pub lexical: f64,
    /// The semantic contribution to the score.
    pub semantic: f64,
    /// The rerank contribution to the score.
    pub rerank: f64,
    /// Whether the result's semantic contribution was stale.
    pub stale: bool,
}

/// Why a document was refused.
///
/// The reason is part of the answer: a caller that cannot read the
/// document and a caller that read a document it does not know are two
/// different failures, and a caller that shows one of them as "no
/// results" is showing a lie. `core::error::Error` is not available in
/// `no_std`, so the reason is carried by [`core::fmt::Display`] alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResultParseError {
    /// The document is not a JSON object.
    NotAnObject,
    /// The `schema` field is not `"rgy.result.v1"`.
    WrongSchema {
        /// The schema string the document carried.
        found: String,
    },
    /// A required field is absent.
    MissingField(&'static str),
    /// A field is present but has the wrong type — a number where a string
    /// belongs, a string where a number belongs, and a count that cannot
    /// be true (negative, fractional, or beyond the wire's limit).
    WrongType(&'static str),
    /// The bytes are not valid UTF-8, and a wire line is UTF-8.
    InvalidUtf8,
}

impl fmt::Display for ResultParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ResultParseError::NotAnObject => {
                write!(f, "the document is not a JSON object")
            }
            ResultParseError::WrongSchema { found } => {
                write!(
                    f,
                    "the schema is \"{found}\", and this reader only reads \"{RESULT_SCHEMA}\""
                )
            }
            ResultParseError::MissingField(name) => {
                write!(f, "the field \"{name}\" is missing")
            }
            ResultParseError::WrongType(name) => {
                write!(f, "the field \"{name}\" has the wrong type")
            }
            ResultParseError::InvalidUtf8 => {
                write!(f, "the bytes are not valid UTF-8")
            }
        }
    }
}

/// Parse one `rgy.result.v1` document. Returns `None` on anything refused.
///
/// A thin wrapper over [`parse_result_set_checked`], for the caller that
/// does not need the reason.
pub fn parse_result_set(line: &str) -> Option<ResultSetV1> {
    parse_result_set_checked(line).ok()
}

/// Parse one `rgy.result.v1` document, saying why it was refused.
///
/// The `schema` field is checked **first**, before any other field is
/// read: a document that names another schema is refused as
/// [`ResultParseError::WrongSchema`], whatever else it carries.
pub fn parse_result_set_checked(line: &str) -> Result<ResultSetV1, ResultParseError> {
    let v = crate::parse_json_ref(line).map_err(|_| ResultParseError::NotAnObject)?;
    if v.as_object().is_none() {
        return Err(ResultParseError::NotAnObject);
    }
    // The schema is checked first, before anything else is read: a reader
    // that accepted an unknown schema would show a future format's fields
    // as today's.
    let schema = match v.get("schema") {
        Some(s) => s.as_str().ok_or(ResultParseError::WrongType("schema"))?,
        None => return Err(ResultParseError::MissingField("schema")),
    };
    if schema != RESULT_SCHEMA {
        return Err(ResultParseError::WrongSchema {
            found: schema.to_string(),
        });
    }
    let total = count_field(&v, "total")?;
    let items = field(&v, "results")?
        .as_array()
        .ok_or(ResultParseError::WrongType("results"))?;
    let mut results = Vec::with_capacity(items.len());
    for item in items {
        results.push(result_of(item)?);
    }
    Ok(ResultSetV1 {
        schema: schema.to_string(),
        total,
        results,
    })
}

/// Parse UTF-8 bytes holding one `rgy.result.v1` document. Returns `None`
/// on anything refused, invalid UTF-8 included.
///
/// A thin wrapper over [`parse_result_set_bytes_checked`].
pub fn parse_result_set_bytes(bytes: &[u8]) -> Option<ResultSetV1> {
    parse_result_set_bytes_checked(bytes).ok()
}

/// Parse UTF-8 bytes holding one `rgy.result.v1` document, saying why the
/// bytes were refused.
///
/// The wire carries UTF-8 strings, so bytes that are not UTF-8 cannot be
/// a wire line at all, and they are refused as
/// [`ResultParseError::InvalidUtf8`] before any parsing happens.
pub fn parse_result_set_bytes_checked(bytes: &[u8]) -> Result<ResultSetV1, ResultParseError> {
    let line = core::str::from_utf8(bytes).map_err(|_| ResultParseError::InvalidUtf8)?;
    parse_result_set_checked(line)
}

/// The field of an object, by name, when the object has it.
fn field<'a, 'b>(
    v: &'b JsonRef<'a>,
    name: &'static str,
) -> Result<&'b JsonRef<'a>, ResultParseError> {
    v.get(name).ok_or(ResultParseError::MissingField(name))
}

/// A string field: present, and a string.
fn str_field(v: &JsonRef<'_>, name: &'static str) -> Result<String, ResultParseError> {
    field(v, name)?
        .as_str()
        .map(ToString::to_string)
        .ok_or(ResultParseError::WrongType(name))
}

/// A number field: present, and a number. A score is any number the wire
/// carries, negative included — a score is a measurement, not a count.
fn num_field(v: &JsonRef<'_>, name: &'static str) -> Result<f64, ResultParseError> {
    field(v, name)?
        .as_num()
        .ok_or(ResultParseError::WrongType(name))
}

/// A count field: a number that is a count of things, under the wire's
/// own rule ([`crate::count_of`]) — not negative, whole, and within the
/// limit the wire carries exactly.
fn count_field(v: &JsonRef<'_>, name: &'static str) -> Result<usize, ResultParseError> {
    crate::count_of(num_field(v, name)?).ok_or(ResultParseError::WrongType(name))
}

/// A `u64` field: a number the wire carries exactly and that is not
/// negative — the same rule a session id follows, and the rule lives in
/// the crate root so both sides of the wire agree about it.
fn u64_field(v: &JsonRef<'_>, name: &'static str) -> Result<u64, ResultParseError> {
    crate::session_id(num_field(v, name)?).ok_or(ResultParseError::WrongType(name))
}

/// A `u32` field: a number the reader can hold in a `u32` and that is not
/// negative — the same rule a span offset follows.
fn u32_field(v: &JsonRef<'_>, name: &'static str) -> Result<u32, ResultParseError> {
    crate::span_offset(num_field(v, name)?).ok_or(ResultParseError::WrongType(name))
}

/// One entry of the `results` array.
fn result_of(v: &JsonRef<'_>) -> Result<ResultV1, ResultParseError> {
    if v.as_object().is_none() {
        return Err(ResultParseError::NotAnObject);
    }
    let rank = count_field(v, "rank")?;
    let id = u64_field(v, "id")?;
    let path = str_field(v, "path")?;
    let chunk = field(v, "chunk")?;
    if chunk.as_object().is_none() {
        return Err(ResultParseError::WrongType("chunk"));
    }
    let ordinal = u32_field(chunk, "ordinal")?;
    let byte_offset = u64_field(chunk, "byte_offset")?;
    let byte_len = u64_field(chunk, "byte_len")?;
    let section = str_field(chunk, "section")?;
    let score = num_field(v, "score")?;
    let scores = field(v, "scores")?;
    if scores.as_object().is_none() {
        return Err(ResultParseError::WrongType("scores"));
    }
    let lexical = num_field(scores, "lexical")?;
    let semantic = num_field(scores, "semantic")?;
    let rerank = num_field(scores, "rerank")?;
    // `stale` is the one optional field, and a missing optional flag reads
    // as false: a document that does not say "stale" is a document whose
    // results are not stale — the conservative answer, the one that
    // promises the least. A field that is present but not a boolean is
    // still refused: a flag that is not a flag is not a false.
    let stale = match v.get("stale") {
        Some(b) => b.as_bool().ok_or(ResultParseError::WrongType("stale"))?,
        None => false,
    };
    Ok(ResultV1 {
        rank,
        id,
        path,
        ordinal,
        byte_offset,
        byte_len,
        section,
        score,
        lexical,
        semantic,
        rerank,
        stale,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The exact document of the schema, parsed field by field.
    #[test]
    fn a_full_document_parses_field_by_field() {
        let set = parse_result_set(
            r#"{"schema":"rgy.result.v1","total":1,"results":[{"rank":1,"id":1,"path":"C:/docs/samba.md","chunk":{"ordinal":0,"byte_offset":0,"byte_len":148,"section":"Idmap"},"score":1.45,"scores":{"lexical":1.45,"semantic":0,"rerank":0},"stale":false}]}"#,
        )
        .expect("the document is read");
        assert_eq!(set.schema, "rgy.result.v1");
        assert_eq!(set.total, 1);
        assert_eq!(set.results.len(), 1);
        let r = &set.results[0];
        assert_eq!(r.rank, 1);
        assert_eq!(r.id, 1);
        assert_eq!(r.path, "C:/docs/samba.md");
        assert_eq!(r.ordinal, 0);
        assert_eq!(r.byte_offset, 0);
        assert_eq!(r.byte_len, 148);
        assert_eq!(r.section, "Idmap");
        assert_eq!(r.score, 1.45);
        assert_eq!(r.lexical, 1.45);
        assert_eq!(r.semantic, 0.0);
        assert_eq!(r.rerank, 0.0);
        assert!(!r.stale);
    }

    /// A document whose schema is anything else is refused, and the
    /// checked reader says which schema it found.
    #[test]
    fn a_document_with_another_schema_is_refused() {
        let line = r#"{"schema":"rgy.result.v2","total":0,"results":[]}"#;
        assert_eq!(parse_result_set(line), None);
        assert_eq!(
            parse_result_set_checked(line),
            Err(ResultParseError::WrongSchema {
                found: "rgy.result.v2".to_string()
            })
        );
    }

    /// The schema is checked first: a document with a wrong schema and no
    /// `results` at all is refused for the schema, not for the missing
    /// field.
    #[test]
    fn the_schema_is_checked_before_any_other_field() {
        let line = r#"{"schema":"rgy.other.v9"}"#;
        assert_eq!(
            parse_result_set_checked(line),
            Err(ResultParseError::WrongSchema {
                found: "rgy.other.v9".to_string()
            }),
            "the schema is read before `total` and `results` are even looked at"
        );
    }

    /// A document without `results` is refused, and the checked reader
    /// names the field.
    #[test]
    fn a_document_missing_results_is_refused() {
        let line = r#"{"schema":"rgy.result.v1","total":3}"#;
        assert_eq!(parse_result_set(line), None);
        assert_eq!(
            parse_result_set_checked(line),
            Err(ResultParseError::MissingField("results"))
        );
    }

    /// A `path` that is a number is not a path: a path over the wire is a
    /// JSON string.
    #[test]
    fn a_path_that_is_a_number_is_refused() {
        let line = r#"{"schema":"rgy.result.v1","total":1,"results":[{"rank":1,"id":1,"path":42,"chunk":{"ordinal":0,"byte_offset":0,"byte_len":1,"section":"s"},"score":1,"scores":{"lexical":1,"semantic":0,"rerank":0},"stale":false}]}"#;
        assert_eq!(parse_result_set(line), None);
        assert_eq!(
            parse_result_set_checked(line),
            Err(ResultParseError::WrongType("path"))
        );
    }

    /// A document that is not an object at all is refused.
    #[test]
    fn a_document_that_is_not_an_object_is_refused() {
        assert_eq!(parse_result_set("[1,2]"), None);
        assert_eq!(
            parse_result_set_checked("[1,2]"),
            Err(ResultParseError::NotAnObject)
        );
        // And a line that is not JSON at all is not an object either.
        assert_eq!(
            parse_result_set_checked("not json"),
            Err(ResultParseError::NotAnObject)
        );
    }

    /// Bytes that are not UTF-8 are refused before any parsing.
    #[test]
    fn invalid_utf8_bytes_are_refused() {
        assert_eq!(parse_result_set_bytes(&[0xff, 0xfe, 0xfd]), None);
        assert_eq!(
            parse_result_set_bytes_checked(&[0xff, 0xfe, 0xfd]),
            Err(ResultParseError::InvalidUtf8)
        );
        // And valid UTF-8 bytes parse like the string they are.
        let line = r#"{"schema":"rgy.result.v1","total":0,"results":[]}"#;
        assert_eq!(
            parse_result_set_bytes(line.as_bytes()),
            parse_result_set(line)
        );
    }

    /// An empty result set is a result set: the array may be empty, and
    /// the total says so.
    #[test]
    fn an_empty_results_array_parses_with_total_zero() {
        let set = parse_result_set(r#"{"schema":"rgy.result.v1","total":0,"results":[]}"#)
            .expect("the empty set is read");
        assert_eq!(set.total, 0);
        assert!(set.results.is_empty());
    }

    /// The three fields of `scores` land in `lexical`, `semantic` and
    /// `rerank` respectively — three different values, so a mix-up
    /// between them fails.
    #[test]
    fn the_scores_fields_land_in_their_own_slots() {
        let set = parse_result_set(
            r#"{"schema":"rgy.result.v1","total":1,"results":[{"rank":1,"id":7,"path":"a.txt","chunk":{"ordinal":2,"byte_offset":64,"byte_len":32,"section":"Intro"},"score":9.5,"scores":{"lexical":1.5,"semantic":2.5,"rerank":3.5},"stale":true}]}"#,
        )
        .expect("the document is read");
        let r = &set.results[0];
        assert_eq!(r.score, 9.5);
        assert_eq!(r.lexical, 1.5, "lexical is the lexical field");
        assert_eq!(r.semantic, 2.5, "semantic is the semantic field");
        assert_eq!(r.rerank, 3.5, "rerank is the rerank field");
        assert_eq!(r.id, 7);
        assert_eq!(r.ordinal, 2);
        assert_eq!(r.byte_offset, 64);
        assert_eq!(r.byte_len, 32);
        assert_eq!(r.section, "Intro");
    }

    /// `stale` is read as a boolean, and a document without it reads as
    /// false — a missing optional flag is false.
    #[test]
    fn stale_is_a_boolean_and_missing_stale_is_false() {
        let with_true = parse_result_set(
            r#"{"schema":"rgy.result.v1","total":1,"results":[{"rank":1,"id":1,"path":"a","chunk":{"ordinal":0,"byte_offset":0,"byte_len":1,"section":"s"},"score":1,"scores":{"lexical":1,"semantic":0,"rerank":0},"stale":true}]}"#,
        )
        .expect("the document is read");
        assert!(with_true.results[0].stale);

        let without = parse_result_set(
            r#"{"schema":"rgy.result.v1","total":1,"results":[{"rank":1,"id":1,"path":"a","chunk":{"ordinal":0,"byte_offset":0,"byte_len":1,"section":"s"},"score":1,"scores":{"lexical":1,"semantic":0,"rerank":0}}]}"#,
        )
        .expect("the document is read");
        assert!(
            !without.results[0].stale,
            "a missing stale defaults to false"
        );

        // A stale that is not a boolean is refused, not read as false.
        let wrong = r#"{"schema":"rgy.result.v1","total":1,"results":[{"rank":1,"id":1,"path":"a","chunk":{"ordinal":0,"byte_offset":0,"byte_len":1,"section":"s"},"score":1,"scores":{"lexical":1,"semantic":0,"rerank":0},"stale":1}]}"#;
        assert_eq!(
            parse_result_set_checked(wrong),
            Err(ResultParseError::WrongType("stale"))
        );
    }

    /// The reason a refusal is reported is a sentence a person can read.
    #[test]
    fn the_error_says_why_in_words() {
        assert_eq!(
            ResultParseError::WrongSchema {
                found: "rgy.result.v2".to_string()
            }
            .to_string(),
            "the schema is \"rgy.result.v2\", and this reader only reads \"rgy.result.v1\""
        );
        assert_eq!(
            ResultParseError::MissingField("results").to_string(),
            "the field \"results\" is missing"
        );
        assert_eq!(
            ResultParseError::WrongType("path").to_string(),
            "the field \"path\" has the wrong type"
        );
        assert_eq!(
            ResultParseError::NotAnObject.to_string(),
            "the document is not a JSON object"
        );
        assert_eq!(
            ResultParseError::InvalidUtf8.to_string(),
            "the bytes are not valid UTF-8"
        );
    }
}
