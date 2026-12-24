// SPDX-License-Identifier: AGPL-3.0-only

//! Retrieval arm: spawns `searchctl --lexical|--semantic|--hybrid <query> --json` and parses `rgy.result.v1`.

use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use rgy_launcher::text::Lang;
use rgy_launcher::{Answer, text::fill};
use rgy_proto::result::{ResultSetV1, parse_result_set_checked};

/// Default timeout matching the launcher window.
pub const RETRIEVAL_WINDOW: Duration = Duration::from_secs(2);

/// The retrieval mode to pass to `searchctl`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RetrievalMode {
    #[default]
    Lexical,
    Semantic,
    Hybrid,
}

impl RetrievalMode {
    fn flag(self) -> &'static str {
        match self {
            RetrievalMode::Lexical => "--lexical",
            RetrievalMode::Semantic => "--semantic",
            RetrievalMode::Hybrid => "--hybrid",
        }
    }
}

/// Runs `searchctl --lexical <query> --limit <limit> --json` within `window`.
pub fn search(
    binary: &str,
    query: &str,
    limit: usize,
    window: Duration,
    lang: Lang,
) -> Result<Answer, String> {
    search_with_options(
        binary,
        query,
        limit,
        RetrievalMode::Lexical,
        None,
        window,
        lang,
    )
}

/// One retrieval search with explicit retrieval mode and optional ordered language preference (`--lang-order <csv>`).
pub fn search_with_options(
    binary: &str,
    query: &str,
    limit: usize,
    mode: RetrievalMode,
    lang_order: Option<&str>,
    window: Duration,
    lang: Lang,
) -> Result<Answer, String> {
    let words = words(lang);
    // `window` covers spawn and reading; refuse if already expired.
    let deadline = Instant::now() + window;
    if Instant::now() >= deadline {
        return Err(fill(words.no_time, &[&said(window)]));
    }

    let mut command = Command::new(binary);
    command.arg(mode.flag());
    command.arg(query);
    command.arg("--limit");
    command.arg(limit.to_string());
    if let Some(csv) = lang_order {
        let trimmed = csv.trim();
        if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("auto") {
            command.arg("--lang-order");
            command.arg(trimmed);
        }
    }
    command.arg("--json");
    command.stdout(Stdio::piped());
    // Null stderr so an undrained pipe cannot deadlock.
    command.stderr(Stdio::null());
    // Suppress console popup on Windows.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = command
        .spawn()
        .map_err(|e| words.not_runnable.replace("{e}", &e.to_string()))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| words.no_output.to_string())?;

    // Drain stdout on the shared bounded reader pool so timeout does not leak threads.
    let (tx, rx) = mpsc::channel();
    crate::rgx::READERS.submit(Box::new(move || {
        // Lossy UTF-8 decoding avoids dropping the answer on stray bytes.
        let mut bytes = Vec::new();
        let _ = std::io::BufReader::new(stdout).read_to_end(&mut bytes);
        let _ = tx.send(String::from_utf8_lossy(&bytes).into_owned());
    }));

    let left = deadline.saturating_duration_since(Instant::now());
    let text = match rx.recv_timeout(left) {
        Ok(text) => text,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(fill(words.no_answer, &[&said(left)]));
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(words.ended_silent.to_string());
        }
    };

    // `searchctl` exits 1 when nothing matched; other non-zero codes are failures.
    let status = child
        .wait()
        .map_err(|e| words.ended_badly.replace("{e}", &e.to_string()))?;
    if !status.success() && status.code() != Some(1) {
        return Err(words.failed.replace("{status}", &status.to_string()));
    }
    read_answer(&text, lang)
}

/// Retrieval search source backed by a `searchctl` binary.
pub struct RetrievalSource {
    binary: String,
    window: Duration,
    lang: Lang,
}

impl RetrievalSource {
    pub fn new(binary: impl Into<String>, lang: Lang) -> RetrievalSource {
        RetrievalSource::with_window(binary, RETRIEVAL_WINDOW, lang)
    }

    pub fn with_window(binary: impl Into<String>, window: Duration, lang: Lang) -> RetrievalSource {
        RetrievalSource {
            binary: binary.into(),
            window,
            lang,
        }
    }

    #[allow(dead_code)]
    pub fn search(&self, query: &str, limit: usize) -> Result<Answer, String> {
        search(&self.binary, query, limit, self.window, self.lang)
    }

    /// The answer to `query` using the requested mode and optional ordered language preference.
    pub fn search_with_lang_order(
        &self,
        query: &str,
        limit: usize,
        mode: RetrievalMode,
        lang_order: Option<&str>,
    ) -> Result<Answer, String> {
        search_with_options(
            &self.binary,
            query,
            limit,
            mode,
            lang_order,
            self.window,
            self.lang,
        )
    }
}

/// Parses `rgy.result.v1` stdout into an [`Answer`]; rejects empty or mismatched schemas.
fn read_answer(text: &str, lang: Lang) -> Result<Answer, String> {
    let words = words(lang);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(words.ended_silent.to_string());
    }
    // Try full output first (handles pretty-printed JSON), then the first non-empty line.
    let line = trimmed.lines().map(str::trim).find(|l| !l.is_empty());
    let set = match parse_result_set_checked(trimmed) {
        Ok(set) => set,
        Err(whole) => {
            let Some(line) = line else {
                return Err(words.ended_silent.to_string());
            };
            parse_result_set_checked(line)
                .map_err(|_| words.bad_document.replace("{reason}", &whole.to_string()))?
        }
    };
    Ok(to_answer(&set))
}

/// Maps `ResultSetV1` onto [`Answer`] in document order with empty name `spans` and `folders = false`.
fn to_answer(set: &ResultSetV1) -> Answer {
    let mut answer = Answer::default();
    for result in &set.results {
        answer.paths.push(result.path.clone());
        answer.spans.push(Vec::new());
        let bytes = format!(
            "bytes {}..{}",
            result.byte_offset,
            result.byte_offset.saturating_add(result.byte_len)
        );
        answer.contexts.push(if result.section.is_empty() {
            format!("chunk {} · {bytes}", result.ordinal)
        } else {
            format!("{} · chunk {} · {bytes}", result.section, result.ordinal)
        });
        answer.folders.push(false);
        answer.clouds.push(false);
    }
    answer
}

/// `--retrieval` without `--query` is a refusal, in the launcher's words.
pub fn needs_a_query(lang: Lang) -> String {
    words(lang).needs_query.to_string()
}

/// The machine has no `searchctl` binary: the arm has nothing to run.
pub fn no_binary(lang: Lang) -> String {
    words(lang).no_binary.to_string()
}

/// `--retrieval` and `--pick` together are refused, in the launcher's words.
pub fn no_pick(lang: Lang) -> String {
    words(lang).no_pick.to_string()
}

/// The window, in a sentence.
fn said(window: Duration) -> String {
    if window.as_secs() == 0 {
        format!("{} ms", window.as_millis())
    } else {
        format!("{} s", window.as_secs())
    }
}

struct Words {
    not_runnable: &'static str,
    no_output: &'static str,
    no_time: &'static str,
    no_answer: &'static str,
    ended_silent: &'static str,
    bad_document: &'static str,
    failed: &'static str,
    ended_badly: &'static str,
    needs_query: &'static str,
    no_binary: &'static str,
    no_pick: &'static str,
}

fn words(lang: Lang) -> Words {
    match lang {
        Lang::Portuguese => Words {
            not_runnable: "o searchctl não pôde ser executado: {e}",
            no_output: "o searchctl não devolveu nada",
            no_time: "a janela acabou antes de a busca começar: {}",
            no_answer: "o searchctl não respondeu em {}",
            ended_silent: "o searchctl terminou sem responder",
            bad_document: "o searchctl respondeu com um documento que este leitor recusa: {reason}",
            failed: "o searchctl falhou ({status})",
            ended_badly: "o searchctl terminou mal: {e}",
            needs_query: "--retrieval responde a uma pergunta: dê --query <texto>",
            no_binary: "o braço de retrieval precisa do binário searchctl no PATH",
            no_pick: "--retrieval não entrega os resultados a um picker; --pick é para as respostas do daemon",
        },
        _ => Words {
            not_runnable: "searchctl could not be run: {e}",
            no_output: "searchctl returned nothing",
            no_time: "the window was gone before the search started: {}",
            no_answer: "searchctl did not answer in {}",
            ended_silent: "searchctl ended without answering",
            bad_document: "searchctl answered with a document this reader refuses: {reason}",
            failed: "searchctl failed ({status})",
            ended_badly: "searchctl ended badly: {e}",
            needs_query: "--retrieval answers one query: give --query <text>",
            no_binary: "the retrieval arm needs the searchctl binary on the PATH",
            no_pick: "--retrieval does not hand its results to a picker; --pick is for the daemon's answers",
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Non-alphabetical fixture (one with section, one without) to catch re-sorting.
    const TWO: &str = r#"{"schema":"rgy.result.v1","total":2,"results":[
        {"rank":1,"id":1,"path":"C:/docs/zz-last.md","chunk":{"ordinal":0,"byte_offset":0,"byte_len":148,"section":"Idmap"},"score":1.45,"scores":{"lexical":1.45,"semantic":0,"rerank":0},"stale":false},
        {"rank":2,"id":2,"path":"C:/docs/aa-first.conf","chunk":{"ordinal":3,"byte_offset":512,"byte_len":64,"section":""},"score":0.9,"scores":{"lexical":0.9,"semantic":0,"rerank":0}}
    ]}"#;

    #[test]
    fn the_mapping_is_exactly_the_answer_model() {
        let set = parse_result_set_checked(TWO).expect("the document is read");
        let answer = to_answer(&set);
        assert_eq!(
            answer.paths,
            vec![
                "C:/docs/zz-last.md".to_string(),
                "C:/docs/aa-first.conf".to_string()
            ],
            "the paths in the document's order, not re-sorted"
        );
        assert_eq!(
            answer.spans,
            vec![Vec::<u32>::new(), Vec::<u32>::new()],
            "one empty span per path: the match is inside the file, not in its name"
        );
        assert_eq!(
            answer.contexts,
            vec![
                "Idmap · chunk 0 · bytes 0..148".to_string(),
                "chunk 3 · bytes 512..576".to_string(),
            ]
        );
        assert_eq!(answer.folders, vec![false, false]);
        assert_eq!(answer.len(), 2);
    }

    #[test]
    fn the_section_decides_the_contexts_shape() {
        let with = parse_result_set_checked(
            r#"{"schema":"rgy.result.v1","total":1,"results":[{"rank":1,"id":9,"path":"a.md","chunk":{"ordinal":7,"byte_offset":2048,"byte_len":32,"section":"TLS"},"score":2,"scores":{"lexical":2,"semantic":0,"rerank":0}}]}"#,
        )
        .expect("read");
        let answer = to_answer(&with);
        assert_eq!(
            answer.contexts,
            vec!["TLS · chunk 7 · bytes 2048..2080".to_string()]
        );

        let without = parse_result_set_checked(
            r#"{"schema":"rgy.result.v1","total":1,"results":[{"rank":1,"id":9,"path":"a.md","chunk":{"ordinal":7,"byte_offset":2048,"byte_len":32,"section":""},"score":2,"scores":{"lexical":2,"semantic":0,"rerank":0}}]}"#,
        )
        .expect("read");
        let answer = to_answer(&without);
        assert_eq!(
            answer.contexts,
            vec!["chunk 7 · bytes 2048..2080".to_string()]
        );
    }

    #[test]
    fn an_empty_result_set_is_an_empty_answer() {
        let answer = read_answer(
            r#"{"schema":"rgy.result.v1","total":0,"results":[]}"#,
            Lang::English,
        )
        .expect("the empty set is an answer");
        assert!(answer.is_empty());
        assert!(answer.paths.is_empty());
        assert!(answer.spans.is_empty());
        assert!(answer.contexts.is_empty());
        assert!(answer.folders.is_empty());
    }

    #[test]
    fn a_wrong_schema_is_an_error_not_an_empty_answer() {
        let err = read_answer(
            r#"{"schema":"rgy.result.v2","total":3,"results":[]}"#,
            Lang::English,
        )
        .expect_err("the wrong schema is refused");
        assert!(
            err.contains("rgy.result.v2") && err.contains("refuses"),
            "the error names the schema it found: {err}"
        );
        let err = read_answer(r#"{"schema":"rgy.other.v9"}"#, Lang::Portuguese)
            .expect_err("the wrong schema is refused");
        assert!(err.contains("recusa"), "{err}");
    }

    #[test]
    fn the_document_is_the_first_non_empty_line() {
        let text = format!("\n  \n{TWO}\n");
        let answer = read_answer(&text, Lang::English).expect("the document is found");
        assert_eq!(answer.paths.len(), 2);
    }

    #[test]
    fn no_document_is_no_answer() {
        let err = read_answer("\n  \n", Lang::English).expect_err("nothing was answered");
        assert!(err.contains("without answering"), "{err}");
    }

    #[test]
    fn a_gone_window_is_refused_before_the_spawn() {
        let err = search(
            "rgy-definitely-not-a-binary",
            "invoice",
            10,
            Duration::ZERO,
            Lang::English,
        )
        .expect_err("there was no time to answer");
        assert!(err.contains("window"), "{err}");
    }

    #[test]
    fn a_missing_binary_is_an_error() {
        let err = search(
            "rgy-definitely-not-a-binary",
            "invoice",
            10,
            Duration::from_secs(5),
            Lang::English,
        )
        .expect_err("the binary is not there");
        assert!(err.contains("searchctl could not be run"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn the_search_runs_the_binary_and_reads_its_document() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!(
            "rgy-rgxy-retrieval-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("fake-searchctl");
        std::fs::write(&script, format!("#!/bin/sh\ncat <<'JSON'\n{TWO}\nJSON\n")).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let answer = search(
            script.to_str().unwrap(),
            "samba",
            10,
            Duration::from_secs(5),
            Lang::English,
        )
        .expect("the search answers");
        assert_eq!(answer.paths.len(), 2);
        assert_eq!(answer.paths[0], "C:/docs/zz-last.md");
        assert_eq!(answer.contexts[0], "Idmap · chunk 0 · bytes 0..148");

        let bad = dir.join("bad-searchctl");
        std::fs::write(
            &bad,
            "#!/bin/sh\ncat <<'JSON'\n{\"schema\":\"rgy.result.v2\",\"total\":0,\"results\":[]}\nJSON\n",
        )
        .unwrap();
        std::fs::set_permissions(&bad, std::fs::Permissions::from_mode(0o755)).unwrap();
        let err = search(
            bad.to_str().unwrap(),
            "samba",
            10,
            Duration::from_secs(5),
            Lang::English,
        )
        .expect_err("the wrong schema is an error");
        assert!(err.contains("rgy.result.v2"), "{err}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
