// SPDX-License-Identifier: AGPL-3.0-only

//! Pure rendering of search results and index status (text and JSON from one model).

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use rgy_proto::Json;

/// One result, as the renderer sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct RenderedHit {
    pub id: u64,
    pub path: Vec<u8>,
    pub ordinal: u32,
    pub start_byte: u64,
    pub end_byte: u64,
    pub score_q16: i64,
    pub lexical_q16: i64,
    pub dense_q16: i64,
    pub exact_q16: i64,
    pub rerank_q16: i64,
    pub lang_boost_q16: i64,
    pub lang: String,
    pub section: String,
    pub stale: bool,
}

/// Render human-readable results, omitting zero-valued signals and flagging stale hits.
pub fn render_result(hits: &[RenderedHit], limit: usize) -> String {
    let mut out = String::new();
    for h in hits.iter().take(limit) {
        let path = String::from_utf8_lossy(&h.path);
        out.push_str(&format!("{:.2} {}:{}\n", score(h.score_q16), path, h.id));
        let mut breakdown = format!("    lexical {:.2}", score(h.lexical_q16));
        if h.dense_q16 != 0 {
            breakdown.push_str(&format!(" · semantic {:.2}", score(h.dense_q16)));
        }
        if h.exact_q16 != 0 {
            breakdown.push_str(&format!(" · exact {:.2}", score(h.exact_q16)));
        }
        if h.rerank_q16 != 0 {
            breakdown.push_str(&format!(" · rerank {:.2}", score(h.rerank_q16)));
        }
        if h.lang_boost_q16 != 0 {
            breakdown.push_str(&format!(" · lang_boost {:.2}", score(h.lang_boost_q16)));
        }
        if !h.lang.is_empty() && h.lang != "und" {
            breakdown.push_str(&format!(" · lang {}", h.lang));
        }
        breakdown.push('\n');
        out.push_str(&breakdown);
        if !h.section.is_empty() {
            out.push_str(&format!("    § {}\n", h.section));
        }
        out.push_str(&format!(
            "    chunk {} · bytes {}..{}\n",
            h.ordinal, h.start_byte, h.end_byte
        ));
        if h.stale {
            out.push_str("    stale: the semantic arm was stale and was left out\n");
        }
    }
    out
}

/// Live daemon metadata reported in status output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DaemonState {
    pub pid: Option<u32>,
    pub uptime_s: Option<u64>,
    pub docs: usize,
}

impl DaemonState {
    /// Human-readable uptime (`6d 04h`, `4h 15m`, or `15m`).
    pub fn uptime_text(&self) -> String {
        let Some(seconds) = self.uptime_s else {
            return String::from("uptime not known");
        };
        let days = seconds / 86_400;
        let hours = (seconds % 86_400) / 3600;
        let minutes = (seconds % 3600) / 60;
        if days > 0 {
            format!("{days}d {hours:02}h")
        } else if hours > 0 {
            format!("{hours}h {minutes:02}m")
        } else {
            format!("{minutes}m")
        }
    }
}

/// The index's state, as the renderer sees it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StatusReport {
    pub generation: u64,
    pub files_total: u64,
    pub files_indexed: u64,
    pub chunks: u64,
    pub embedded_chunks: u64,
    pub pending_chunks: u64,
    pub coverage_permille: u16,
    pub last_full_scan: u32,
    pub model: String,
    pub model_dim: u16,
    pub semantic_stale: bool,
    pub lexical_fresh: bool,
    pub encrypted: bool,
    pub encryption_iterations: u32,
    pub daemon: Option<DaemonState>,
    /// Detected corpus languages in descending order: `(code, permille)`.
    pub languages: Vec<(String, u16)>,
    pub majority_lang: Option<String>,
    pub model_warning: Option<String>,
}

impl StatusReport {
    /// Coverage percentage formatted with one decimal place.
    pub fn coverage_percent(&self) -> String {
        let tenths = self.coverage_permille / 10;
        let hundredths = self.coverage_permille % 10;
        format!("{}.{}%", tenths, hundredths)
    }
}

/// Render the status for a person.
pub fn render_status(report: &StatusReport) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "lexical index:   {}\n",
        if report.lexical_fresh {
            "fresh"
        } else {
            "stale"
        }
    ));
    out.push_str(&format!(
        "semantic index:  {} coverage  (embedded {} / eligible {})\n",
        report.coverage_percent(),
        report.embedded_chunks,
        report.chunks
    ));
    out.push_str(&format!(
        "files:           {}  (chunks {})\n",
        report.files_indexed, report.chunks
    ));
    out.push_str(&format!("pending chunks:  {}\n", report.pending_chunks));
    // Format epoch seconds as UTC; 0 means unrecorded, not "never".
    out.push_str(&format!(
        "last full scan:  {}\n",
        if report.last_full_scan == 0 {
            String::from("not recorded")
        } else {
            rgy_core::time::format_utc(report.last_full_scan as u64)
        }
    ));
    out.push_str(&format!(
        "model:           {}{}\n",
        report.model,
        if report.model_dim > 0 {
            format!("  · dim {}", report.model_dim)
        } else {
            String::new()
        }
    ));
    out.push_str(&format!("generation:      {}\n", report.generation));
    match report.daemon {
        Some(daemon) => {
            let pid = match daemon.pid {
                Some(pid) => format!("pid {pid}, "),
                None => String::new(),
            };
            out.push_str(&format!(
                "daemon:          running ({pid}uptime {})\n",
                daemon.uptime_text()
            ));
        }
        None => out.push_str("daemon:          not running\n"),
    }
    out.push_str(&format!(
        "encryption:      {}\n",
        if report.encrypted {
            format!(
                "on (XChaCha20-Poly1305, PBKDF2-HMAC-SHA256, {} iterations)",
                report.encryption_iterations
            )
        } else {
            String::from("off (the index is readable by anyone with the disk)")
        }
    ));
    if !report.languages.is_empty() {
        let formatted: Vec<String> = report
            .languages
            .iter()
            .take(5)
            .map(|(code, pm)| format!("{code} {}.{}%", pm / 10, pm % 10))
            .collect();
        out.push_str(&format!("languages:       {}\n", formatted.join(", ")));
    }
    if let Some(majority) = &report.majority_lang {
        out.push_str(&format!("majority lang:   {majority}\n"));
    }
    if let Some(warn) = &report.model_warning {
        out.push_str(&format!("\nwarning: {warn}\n"));
    }
    if report.semantic_stale {
        out.push_str("\nwarning: the semantic index is stale — semantic results are omitted\n");
    }
    out
}

/// The JSON form of a result set, in the `rgy.result.v1` schema.
pub fn render_result_json(hits: &[RenderedHit], limit: usize) -> Json {
    let results: Vec<Json> = hits
        .iter()
        .take(limit)
        .map(|h| {
            Json::Obj(vec![
                ("rank".into(), Json::Num(h.id as f64)),
                ("id".into(), Json::Num(h.id as f64)),
                (
                    "path".into(),
                    Json::Str(String::from_utf8_lossy(&h.path).into_owned()),
                ),
                (
                    "chunk".into(),
                    Json::Obj(vec![
                        ("ordinal".into(), Json::Num(h.ordinal as f64)),
                        ("byte_offset".into(), Json::Num(h.start_byte as f64)),
                        (
                            "byte_len".into(),
                            Json::Num((h.end_byte - h.start_byte) as f64),
                        ),
                        ("section".into(), Json::Str(h.section.clone())),
                    ]),
                ),
                ("score".into(), Json::Num(score(h.score_q16))),
                (
                    "scores".into(),
                    Json::Obj(vec![
                        ("lexical".into(), Json::Num(score(h.lexical_q16))),
                        ("semantic".into(), Json::Num(score(h.dense_q16))),
                        ("exact".into(), Json::Num(score(h.exact_q16))),
                        ("rerank".into(), Json::Num(score(h.rerank_q16))),
                        ("lang_boost".into(), Json::Num(score(h.lang_boost_q16))),
                    ]),
                ),
                (
                    "lang".into(),
                    Json::Str(if h.lang.is_empty() {
                        String::from("und")
                    } else {
                        h.lang.clone()
                    }),
                ),
                ("stale".into(), Json::Bool(h.stale)),
            ])
        })
        .collect();
    Json::Obj(vec![
        ("schema".into(), Json::Str("rgy.result.v1".into())),
        ("total".into(), Json::Num(results.len() as f64)),
        ("results".into(), Json::Arr(results)),
    ])
}

/// The JSON form of the status.
pub fn render_status_json(report: &StatusReport) -> Json {
    Json::Obj(vec![
        ("schema".into(), Json::Str("rgy.status.v1".into())),
        ("generation".into(), Json::Num(report.generation as f64)),
        (
            "freshness".into(),
            Json::Obj(vec![
                (
                    "coverage_permille".into(),
                    Json::Num(report.coverage_permille as f64),
                ),
                (
                    "embedded_chunks".into(),
                    Json::Num(report.embedded_chunks as f64),
                ),
                (
                    "pending_chunks".into(),
                    Json::Num(report.pending_chunks as f64),
                ),
                ("lexical_fresh".into(), Json::Bool(report.lexical_fresh)),
                ("semantic_stale".into(), Json::Bool(report.semantic_stale)),
                (
                    "last_full_scan".into(),
                    Json::Num(report.last_full_scan as f64),
                ),
            ]),
        ),
        ("files".into(), Json::Num(report.files_indexed as f64)),
        ("chunks".into(), Json::Num(report.chunks as f64)),
        ("model".into(), Json::Str(report.model.clone())),
        ("model_dim".into(), Json::Num(report.model_dim as f64)),
        (
            "daemon".into(),
            match report.daemon {
                Some(daemon) => Json::Obj(vec![
                    (
                        "pid".into(),
                        match daemon.pid {
                            Some(pid) => Json::Num(pid as f64),
                            None => Json::Null,
                        },
                    ),
                    (
                        "uptime_s".into(),
                        match daemon.uptime_s {
                            Some(seconds) => Json::Num(seconds as f64),
                            None => Json::Null,
                        },
                    ),
                    ("docs".into(), Json::Num(daemon.docs as f64)),
                ]),
                None => Json::Null,
            },
        ),
        (
            "languages".into(),
            Json::Obj(vec![
                (
                    "majority".into(),
                    match &report.majority_lang {
                        Some(m) => Json::Str(m.clone()),
                        None => Json::Null,
                    },
                ),
                (
                    "distribution".into(),
                    Json::Arr(
                        report
                            .languages
                            .iter()
                            .map(|(code, pm)| {
                                Json::Obj(vec![
                                    ("lang".into(), Json::Str(code.clone())),
                                    ("permille".into(), Json::Num(f64::from(*pm))),
                                ])
                            })
                            .collect(),
                    ),
                ),
            ]),
        ),
        (
            "encryption".into(),
            Json::Obj(vec![
                ("enabled".into(), Json::Bool(report.encrypted)),
                (
                    "iterations".into(),
                    Json::Num(report.encryption_iterations as f64),
                ),
                (
                    "algorithm".into(),
                    Json::Str(String::from("XChaCha20-Poly1305")),
                ),
            ]),
        ),
    ])
}

fn score(q16: i64) -> f64 {
    q16 as f64 / 65536.0
}

/// Serialize JSON using `rgy_proto::escape_json_string`.
pub fn to_json_string(value: &Json) -> String {
    let mut out = String::new();
    write_json(&mut out, value);
    out
}

fn write_json(out: &mut String, value: &Json) {
    match value {
        Json::Str(s) => {
            out.push('"');
            out.push_str(&rgy_proto::escape_json_string(s));
            out.push('"');
        }
        Json::Num(n) => {
            // Emit exact integers without decimals (`core` has no `fract`/`round`).
            if n.abs() < 9.0e15 && (*n as i64) as f64 == *n {
                out.push_str(&format!("{}", *n as i64));
            } else {
                out.push_str(&format!("{n}"));
            }
        }
        Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Json::Null => out.push_str("null"),
        Json::Arr(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_json(out, item);
            }
            out.push(']');
        }
        Json::Obj(fields) => {
            out.push('{');
            for (i, (key, item)) in fields.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push('"');
                out.push_str(&rgy_proto::escape_json_string(key));
                out.push_str("\":");
                write_json(out, item);
            }
            out.push('}');
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit() -> RenderedHit {
        RenderedHit {
            id: 42,
            path: b"/home/user/docs/samba.md".to_vec(),
            ordinal: 2,
            start_byte: 4096,
            end_byte: 5583,
            score_q16: 59_719,
            lexical_q16: 53_739,
            dense_q16: 48_484,
            exact_q16: 0,
            rerank_q16: 0,
            lang_boost_q16: 0,
            lang: String::from("en"),
            section: String::from("Idmap configuration"),
            stale: false,
        }
    }

    #[test]
    fn a_result_shows_the_path_the_score_and_the_breakdown() {
        let text = render_result(&[hit()], 10);
        assert!(text.contains("/home/user/docs/samba.md"), "{text}");
        assert!(text.contains("0.91"), "{text}");
        assert!(text.contains("lexical 0.82"), "{text}");
        assert!(text.contains("semantic 0.74"), "{text}");
        assert!(text.contains("§ Idmap configuration"), "{text}");
        assert!(text.contains("bytes 4096..5583"), "{text}");
    }

    #[test]
    fn a_stale_hit_says_so() {
        let mut h = hit();
        h.stale = true;
        let text = render_result(&[h], 10);
        assert!(text.contains("stale"), "{text}");
    }

    #[test]
    fn the_limit_is_honoured() {
        let text = render_result(&[hit(), hit(), hit()], 2);
        assert_eq!(text.matches("samba.md").count(), 2);
    }

    #[test]
    fn the_status_shows_the_coverage_to_a_tenth() {
        let r = StatusReport {
            coverage_permille: 984,
            embedded_chunks: 122_914,
            files_indexed: 124_913,
            pending_chunks: 137,
            semantic_stale: true,
            lexical_fresh: true,
            ..Default::default()
        };
        let text = render_status(&r);
        assert!(text.contains("98.4% coverage"), "{text}");
        assert!(text.contains("pending chunks:  137"), "{text}");
        assert!(text.contains("stale"), "{text}");
    }

    #[test]
    fn the_json_carries_the_schema_and_the_breakdown() {
        let json = render_result_json(&[hit()], 10);
        let obj = json.as_object().unwrap();
        assert!(
            obj.iter()
                .any(|(k, v)| k == "schema" && v.as_str() == Some("rgy.result.v1"))
        );
        let results = obj
            .iter()
            .find(|(k, _)| k == "results")
            .and_then(|(_, v)| v.as_array())
            .unwrap();
        assert_eq!(results.len(), 1);
        let first = results[0].as_object().unwrap();
        assert!(
            first
                .iter()
                .any(|(k, v)| k == "path" && v.as_str() == Some("/home/user/docs/samba.md"))
        );
        let scores = first
            .iter()
            .find(|(k, _)| k == "scores")
            .and_then(|(_, v)| v.as_object())
            .unwrap();
        assert!(scores.iter().any(|(k, v)| k == "lexical"
            && v.as_num().is_some_and(|n| (n - 0.82).abs() < 0.01)));
    }

    #[test]
    fn exact_signal_renders_in_text_and_json() {
        let mut h = hit();
        h.lexical_q16 = 0;
        h.dense_q16 = 0;
        h.exact_q16 = 65_536;
        h.score_q16 = 65_536;
        let text = render_result(&[h.clone()], 10);
        assert!(text.contains("exact 1.00"), "{text}");

        let json = render_result_json(&[h], 10);
        let obj = json.as_object().unwrap();
        let results = obj
            .iter()
            .find(|(k, _)| k == "results")
            .and_then(|(_, v)| v.as_array())
            .unwrap();
        let first = results[0].as_object().unwrap();
        let scores = first
            .iter()
            .find(|(k, _)| k == "scores")
            .and_then(|(_, v)| v.as_object())
            .unwrap();
        assert!(
            scores
                .iter()
                .any(|(k, v)| k == "exact" && v.as_num().is_some_and(|n| (n - 1.0).abs() < 0.01))
        );
    }

    #[test]
    fn the_status_json_carries_the_freshness() {
        let r = StatusReport {
            coverage_permille: 984,
            pending_chunks: 137,
            ..Default::default()
        };
        let json = render_status_json(&r);
        let obj = json.as_object().unwrap();
        let freshness = obj
            .iter()
            .find(|(k, _)| k == "freshness")
            .and_then(|(_, v)| v.as_object())
            .unwrap();
        assert!(
            freshness
                .iter()
                .any(|(k, v)| k == "coverage_permille" && v.as_num() == Some(984.0))
        );
        assert!(
            freshness
                .iter()
                .any(|(k, v)| k == "pending_chunks" && v.as_num() == Some(137.0))
        );
    }

    #[test]
    fn the_status_line_always_carries_the_daemon() {
        let without = StatusReport::default();
        let text = render_status(&without);
        assert!(
            text.contains("daemon:          not running"),
            "the status must say the daemon is not running; {text}"
        );

        let with = StatusReport {
            daemon: Some(DaemonState {
                pid: Some(8142),
                uptime_s: Some(6 * 86_400 + 4 * 3600 + 15 * 60),
                docs: 12,
            }),
            ..Default::default()
        };
        let text = render_status(&with);
        assert!(
            text.contains("daemon:          running (pid 8142, uptime 6d 04h)"),
            "the status must name the daemon; {text}"
        );
    }

    #[test]
    fn the_uptime_is_spelled_for_a_reader() {
        let of = |seconds: u64| {
            DaemonState {
                pid: Some(1),
                uptime_s: Some(seconds),
                docs: 0,
            }
            .uptime_text()
        };
        assert_eq!(of(6 * 86_400 + 4 * 3600 + 15 * 60), "6d 04h");
        assert_eq!(of(4 * 3600 + 15 * 60), "4h 15m");
        assert_eq!(of(15 * 60), "15m");
        assert_eq!(
            DaemonState::default().uptime_text(),
            "uptime not known",
            "a daemon that did not say is 'not known', not a made-up number"
        );
    }
}
