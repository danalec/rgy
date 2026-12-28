// SPDX-License-Identifier: AGPL-3.0-only

//! The argument parser.
//!
//! One parser for the whole surface, so a flag cannot mean one thing in the
//! search path and another in the sync path. It is a pure function of its
//! arguments: no clock, no filesystem, no environment.

use alloc::string::String;
use alloc::vec::Vec;

use rgy_core::query::RetrievalMode;

/// What the command line asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// A search. The query is the accumulated positional text.
    Search { query: String, opts: Opts },
    /// Build or refresh the index.
    ///
    /// `rgy sync` builds it; `rgy sync export` and `rgy sync import` are
    /// the exchange.
    Sync { action: SyncAction, opts: Opts },
    /// Report the index's freshness and coverage.
    Status { opts: Opts },
    /// Open the result with this id.
    Open { id: u64, opts: Opts },
    /// Report the index's key, or create one.
    ///
    /// `rgy key` reports; `rgy key init` creates the key material.
    Key { init: bool, opts: Opts },
    /// Save a query under a name.
    Save {
        name: String,
        query: String,
        opts: Opts,
    },
    /// The saved searches: list them, run one, or remove one.
    Saved {
        action: SavedAction,
        name: String,
        opts: Opts,
    },
    /// The remembered queries.
    History {
        limit: usize,
        clear: bool,
        opts: Opts,
    },
    /// The starred files (`stars.tsv` the launcher reads): list, add, remove.
    Stars {
        action: StarsAction,
        path: String,
        opts: Opts,
    },
    /// The models: list them, install one, or remove one.
    Model {
        action: ModelAction,
        id: String,
        grant: bool,
        opts: Opts,
    },
    /// Answer retrieval requests from stdin, one line each.
    ///
    /// The RESIDENT shape: the index, the model and the graph are opened
    /// once, and every question after that is answered from what is
    /// already in memory. The command line pays its start-up on every
    /// invocation; this pays it once.
    Serve { opts: Opts },
    /// Run a Security 3-Lite Model Context Protocol server over stdio.
    Mcp { opts: Opts },
    /// High-throughput prepared-pack store operations (`rgy tv <build|search|update|inspect>`).
    Tv { action: TvAction, args: Vec<String> },
    /// List embedded in-process rgx format adapters and extensions.
    Formats { query: Option<String>, opts: Opts },
    /// Explain claimed adapters, filter facts, and bounded text preview (or outline) for a file.
    Inspect {
        path: String,
        outline: bool,
        opts: Opts,
    },
    /// Return a compact structural TOC / outline for a file.
    Outline { path: String, opts: Opts },
    /// Print the head of a file as plain text (the picker's preview pane).
    Preview { path: String, opts: Opts },
    /// Extract readable text / archive members from a file via embedded rgx adapters.
    Extract {
        path: String,
        member: Option<String>,
        opts: Opts,
    },
    /// Inspect or query metadata facts (.rgx-facts.jsonl + Venturi sidecar) via embedded rgx.
    Facts { path: String, opts: Opts },
    /// Report host CPU tier, config, adapters, and optional external tool diagnostics.
    Doctor { opts: Opts },
    /// Print ready-to-paste MCP server configuration for an AI client.
    McpConfig { client: String, opts: Opts },
}

/// What `rgy tv` was asked to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TvAction {
    /// Build a new `.tvp` / `manifest.tvm` pack store.
    Build,
    /// Search a pack store with the embedded `rgx` engine.
    Search,
    /// Incrementally update an existing pack store.
    Update,
    /// Inspect and verify pack checksums and metadata.
    Inspect,
    /// Reclaim superseded pack bytes into compact packs.
    Compact,
    /// Seal any pending `hot_tail.tvl` frames into `manifest.tvm`.
    Seal,
    /// Append one modified file to `hot_tail.tvl` without rewriting the manifest.
    HotTail,
}

/// What `rgy sync` was asked to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncAction {
    /// Build or refresh the index.
    Build,
    /// Export the index's documents into an exchange bundle.
    Export,
    /// Import a peer's documents into the index.
    Import,
    /// Serve this index's documents to a peer.
    Serve,
    /// Fetch a peer's documents.
    Pull,
}

/// What `rgy saved` was asked to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SavedAction {
    /// List them.
    List,
    /// Run the one named.
    Run,
    /// Remove the one named.
    Remove,
}

/// What `rgy stars` was asked to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StarsAction {
    /// List the starred paths.
    List,
    /// Star a path.
    Add,
    /// Take a star away.
    Remove,
}

/// What `rgy model` was asked to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelAction {
    /// List the installed models.
    List,
    /// Install the one named.
    Install,
    /// Remove the one named.
    Remove,
}

/// The retrieval mode the user asked for, if any.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Let the planner decide.
    Auto,
    Exact,
    Lexical,
    Semantic,
    Hybrid,
    /// The knowledge index: the relationships between the files.
    ///
    /// It is not a retrieval MODE -- it answers a different question --
    /// but it travels with the others because the user asks for it the
    /// same way: as a flag beside a query.
    Structured,
}

impl Mode {
    /// The core's mode, for the planner.
    pub fn as_retrieval(self) -> Option<RetrievalMode> {
        match self {
            Self::Auto => None,
            Self::Exact => Some(RetrievalMode::Exact),
            Self::Lexical => Some(RetrievalMode::Lexical),
            Self::Semantic => Some(RetrievalMode::Semantic),
            Self::Hybrid => Some(RetrievalMode::Hybrid),
            // The knowledge index is not one of the retrieval modes: it
            // answers "which files are about the same thing".
            Self::Structured => None,
        }
    }

    /// The mode's name ON THE WIRE.
    ///
    /// The retrieval request carries the mode as a word, and this is that
    /// word. The three names are the retrieval's own -- `lexical` is the
    /// words, `semantic` is the meaning, `hybrid` is both fused -- and a
    /// name that is not one of them is refused rather than mapped onto
    /// one that is: a mode the caller believes it asked for and did not
    /// get is worse than a refusal.
    pub fn wire_name(self) -> &'static str {
        match self {
            Self::Lexical => "lexical",
            Self::Semantic => "semantic",
            Self::Hybrid => "hybrid",
            // The other two are not retrieval modes: the exact arm is the
            // name engine's question, and the structured surface is a
            // different index. Neither is a mode a retrieval request can
            // name, and the server refuses them.
            Self::Auto => "auto",
            Self::Exact => "exact",
            Self::Structured => "structured",
        }
    }
}

/// Where a content search says what it left out (`--omitted`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OmittedTo {
    #[default]
    Stderr,
    Stdout,
    Off,
}

impl OmittedTo {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "stderr" => Some(Self::Stderr),
            "stdout" => Some(Self::Stdout),
            "off" => Some(Self::Off),
            _ => None,
        }
    }
}

/// Where to pick a listing up (`--from <file>[:<match>][@<index stamp>]`), as a cut listing prints it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Cursor {
    pub file: usize,
    /// Matches of that file already listed.
    pub skip: usize,
    pub stamp: Option<u32>,
}

impl Cursor {
    pub fn parse(s: &str) -> Option<Self> {
        let (at, stamp) = match s.split_once('@') {
            Some((at, stamp)) => (at, Some(stamp.parse().ok()?)),
            None => (s, None),
        };
        let (file, skip) = at.split_once(':').unwrap_or((at, "0"));
        Some(Self {
            file: file.parse().ok()?,
            skip: skip.parse().ok()?,
            stamp,
        })
    }
}

/// Defaults read from `searchctl.conf`; a flag on the command line wins over them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Conf {
    pub limit: Option<usize>,
    pub max_per_file: Option<usize>,
    pub omitted: Option<OmittedTo>,
    pub max_file_size: Option<u64>,
    pub max_files: Option<usize>,
    pub max_matches: Option<usize>,
    pub max_columns: Option<usize>,
}

/// Parse `300`, `64k`, `10M` or `1GiB` into bytes (1024-based).
fn parse_file_size(raw: &str) -> Option<u64> {
    let t = raw.trim();
    let at = t.find(|c: char| !c.is_ascii_digit()).unwrap_or(t.len());
    let (num, unit) = t.split_at(at);
    let mult: u64 = match unit.trim().to_ascii_lowercase().as_str() {
        "" | "b" => 1,
        "k" | "kb" | "kib" => 1 << 10,
        "m" | "mb" | "mib" => 1 << 20,
        "g" | "gb" | "gib" => 1 << 30,
        _ => return None,
    };
    num.parse::<u64>().ok()?.checked_mul(mult)
}

impl Conf {
    /// Parse `key = value` lines (`#` comments), returning what could not be used.
    pub fn parse(text: &str) -> (Self, Vec<String>) {
        let mut conf = Self::default();
        let mut problems = Vec::new();
        for (n, raw) in text.trim_start_matches('\u{feff}').lines().enumerate() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once('=').map(|(k, v)| (k.trim(), v.trim())) else {
                problems.push(alloc::format!("line {}: expected `key = value`", n + 1));
                continue;
            };
            let taken = match key {
                "limit" => value
                    .parse()
                    .map(|v| conf.limit = Some(clamp_limit(v)))
                    .is_ok(),
                "max-per-file" => value
                    .parse()
                    .map(|v| conf.max_per_file = Some(clamp_limit(v)))
                    .is_ok(),
                "max-files" => value.parse().map(|v| conf.max_files = Some(v)).is_ok(),
                "max-matches" => value.parse().map(|v| conf.max_matches = Some(v)).is_ok(),
                "max-columns" => value.parse().map(|v| conf.max_columns = Some(v)).is_ok(),
                "max-file-size" => parse_file_size(value)
                    .map(|v| conf.max_file_size = Some(v))
                    .is_some(),
                "omitted" => OmittedTo::parse(value)
                    .map(|v| conf.omitted = Some(v))
                    .is_some(),
                _ => {
                    problems.push(alloc::format!("line {}: unknown key `{key}`", n + 1));
                    continue;
                }
            };
            if !taken {
                problems.push(alloc::format!(
                    "line {}: bad value `{value}` for `{key}`",
                    n + 1
                ));
            }
        }
        (conf, problems)
    }

    /// Fill in what the command line did not set.
    pub fn apply(&self, opts: &mut Opts) {
        if let Some(v) = self.limit.filter(|_| !opts.limit_given) {
            opts.limit = v;
        }
        opts.max_per_file = opts.max_per_file.or(self.max_per_file);
        opts.omitted = opts.omitted.or(self.omitted);
        opts.max_file_size = opts.max_file_size.or(self.max_file_size);
        opts.max_files = opts.max_files.or(self.max_files);
        opts.max_matches = opts.max_matches.or(self.max_matches);
        opts.max_columns = opts.max_columns.or(self.max_columns);
    }
}

/// The flags every command shares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opts {
    pub root: String,
    pub limit: usize,
    pub json: bool,
    pub index: Option<String>,
    pub reindex: bool,
    pub count: bool,
    pub explain: bool,
    pub max_age: Option<u64>,
    pub threads: Option<usize>,
    pub pick: bool,
    pub fzf_binary: Option<String>,
    pub fzf_arg: Vec<String>,
    /// Do not hand fzf a default `--preview` (the picker's preview pane).
    pub no_preview: bool,
    pub daemon: bool,
    /// The retrieval mode the user asked for.
    pub mode: Mode,
    /// Save the query under this name.
    pub save: Option<String>,
    /// List the saved searches.
    pub saved: bool,
    /// Run the query saved under this name.
    pub use_saved: Option<String>,
    /// Record the query in the local history.
    ///
    /// Off by default: a tool that remembers every query by default keeps
    /// a record of what its user was looking for, and that record should be
    /// a decision rather than a default.
    pub history: bool,
    /// The consent to install a model.
    pub grant: bool,
    /// The model file to install.
    pub file: Option<String>,
    /// The digest the model file must have.
    pub digest: Option<String>,
    /// The dimension of the model's vectors.
    pub dim: u16,
    /// Optional local vocabulary/tokenizer file (`--vocab <path>`).
    pub vocab: Option<String>,
    /// Registry model id to inherit defaults from when installing a local model (`--base <id>`).
    pub base_model: Option<String>,
    /// Custom model kind override (`"embedder"` or `"reranker"`, `--kind`).
    pub model_kind: Option<String>,
    /// Custom tokenizer override (`"unigram"` or `"wordpiece"`, `--tokenizer`).
    pub tokenizer_kind: Option<String>,
    /// Custom pooling override (`"mean"` or `"cls"`, `--pooling`).
    pub pooling: Option<String>,
    /// Custom padding token id override (`--pad-id <n>`).
    pub pad_id: Option<u32>,
    /// Custom max sequence length override (`--max-tokens <n>`).
    pub max_tokens: Option<u32>,
    /// Custom query prefix override (`--query-prefix <text>`).
    pub query_prefix: Option<String>,
    /// Custom passage prefix override (`--passage-prefix <text>`).
    pub passage_prefix: Option<String>,
    /// Custom supported languages override (`--languages <csv|*>`).
    pub languages: Option<String>,
    /// Whether the history is to be cleared.
    pub clear: bool,
    /// Whether the rerank tier is on.
    ///
    /// The design's risk table: "tier 2 stays behind `--rerank`, default
    /// stays tier 1". The tier is the largest single quality win and the
    /// easiest way to blow the latency budget, so it is not on by
    /// default.
    pub rerank: bool,
    /// How many of the top candidates the reranker may judge.
    pub rerank_top: u16,
    /// The consent to reach the network.
    ///
    /// The design's rule: "any external call -- model download, optional
    /// multi-machine sync, agent integration -- requires an interactive
    /// `rgy --allow-network ...` / config flag with a printed scope;
    /// deny-by-default, never implied by a search query."
    pub allow_network: bool,
    /// The address of a peer.
    pub address: Option<String>,
    /// The name this machine answers to, in an exchange.
    pub peer: Option<String>,
    /// The consent to share or to accept an index's documents.
    pub share: bool,
    /// The endpoint the resident server answers on.
    ///
    /// `uds:<path>` on unix and `pipe:<name>` on Windows — the daemon's
    /// own spelling, so a caller that learned one front learned both.
    /// Without it the server answers on the standard streams, which is
    /// the shape a caller that started the process wants.
    pub listen: Option<String>,
    /// Where the resident server's diagnostics go.
    ///
    /// A daemon that answers on a socket has no terminal to write to: a
    /// diagnostic written to a handle that is not there is a diagnostic
    /// that is lost, and a lost diagnostic is how a daemon dies quietly.
    /// The name is the reader's own instruction and is obeyed on every
    /// platform.
    pub log: Option<String>,
    /// Respect `.gitignore` rules during directory enumeration.
    pub gitignore: bool,
    /// Respect `.rgyignore` rules during directory enumeration.
    pub rgyignore: bool,
    /// Skip all symlink entries (`KIND_LINK`) during directory enumeration.
    pub no_symlinks: bool,
    /// Skip descending into remote/FUSE cloud mounts (`FLAG_MOUNT`) on Linux.
    pub skip_remote_fs: bool,
    /// Built-in exclusion profile (`"none"`, `"dev"`, `"cloud"`, `"dev,cloud"` / `"all"`).
    pub exclude_profile: Option<String>,
    /// Extra root-level exclusion patterns (gitignore syntax, repeatable `--exclude`).
    pub excludes: Vec<String>,
    /// Ordered language preference (comma-separated BCP-47 tags, e.g. `"pt-BR,en"` or `"auto"`).
    pub lang_order: Option<String>,
    /// Explicit embedding model id override (e.g. `"intfloat/multilingual-e5-small"`).
    pub model: Option<String>,
    /// Start as an MCP JSON-RPC 2.0 server over stdio.
    pub mcp: bool,
    /// Additional confined roots for `--mcp` (repeatable `--mcp-allow-root <dir>`).
    pub mcp_allow_roots: Vec<String>,
    /// MCP tool exposure profile (`"full"` or `"compact"`).
    pub mcp_profile: Option<String>,
    /// Maximum incoming JSON-RPC frame size in bytes for `--mcp`.
    pub mcp_max_frame_bytes: Option<usize>,
    /// Threshold in bytes before spilling large MCP tool outputs into artifacts (`0` disables spill).
    pub mcp_max_inline_bytes: Option<usize>,
    /// Lock runtime policy mutations (`rgy_policy` set blocked) in `--mcp`.
    pub mcp_lock_config: bool,
    /// Disable in-process format adapters (PDF, Office, archives, SQLite) in `--mcp`.
    pub mcp_no_adapters: bool,
    /// Override secret redaction in `--mcp` (`None` = enabled by default).
    pub mcp_redact_secrets: Option<bool>,
    /// Allow reading sensitive files (`.env`, private keys) in `--mcp` (`false` by default).
    pub mcp_allow_sensitive_files: bool,
    /// Append-only JSONL audit log path for `--mcp`.
    pub mcp_audit_log: Option<String>,
    /// Per-call wall-clock timeout budget in milliseconds for `--mcp`.
    pub mcp_timeout_ms: Option<u64>,
    /// Elastic memory limit policy (`"auto"`, `"<N>%"`, `"<N>[M|G]"`, `"unlimited"`).
    pub mcp_mem_limit: Option<String>,
    /// High-throughput TV pack store directory (`--tv-dir <dir>`).
    pub tv_dir: Option<String>,
    /// Show structural outline instead of preview in `inspect` (`--outline`).
    pub outline: bool,
    /// Case-insensitive archive member filter in `extract` (`--member <substr>`).
    pub member: Option<String>,
    /// JSON paths / pointers to project from `.json`/`.jsonl`/`.ndjson` in `extract` (`--json-path <ptr>`).
    pub json_paths: Vec<String>,
    /// Metadata filter expression in `facts` (`--filter <expr>`).
    pub filter: Option<String>,
    /// Force rebuilding `.rgx-facts.jsonl` + `.venturi` sidecar in `facts` (`--build-index`).
    pub build_index: bool,
    /// Return only `(path, size, mtime)` headers in `facts` (`--headers-only`).
    pub headers_only: bool,
    /// Enable multiline content search (`-U` / `--multiline`).
    pub multiline: bool,
    /// Allow `.` to match newlines (`--multiline-dotall`; implies `multiline`).
    pub multiline_dotall: bool,
    /// Matching lines printed per file in a content listing (`--max-per-file`; `None` is 5).
    pub max_per_file: Option<usize>,
    /// Where the omissions are reported (`--omitted`; `None` is stderr).
    pub omitted: Option<OmittedTo>,
    /// Largest file a content search reads, in bytes (`--max-file-size`; `None` is 1 MiB).
    pub max_file_size: Option<u64>,
    /// Matching files a content search finds before it stops (`--max-files`; `None` is 1000).
    pub max_files: Option<usize>,
    /// Matches a content search finds before it stops (`--max-matches`; `None` is 10 000).
    pub max_matches: Option<usize>,
    /// Widest line printed whole (`--max-columns`; `None` is 200).
    pub max_columns: Option<usize>,
    pub from: Option<Cursor>,
    /// `--limit` was on the command line, so `searchctl.conf` does not replace it.
    pub limit_given: bool,
}

impl Default for Opts {
    fn default() -> Self {
        Self {
            root: String::from("."),
            limit: 50,
            json: false,
            index: None,
            reindex: false,
            count: false,
            explain: false,
            max_age: None,
            threads: None,
            pick: false,
            fzf_binary: None,
            fzf_arg: Vec::new(),
            no_preview: false,
            daemon: false,
            mode: Mode::Auto,
            save: None,
            saved: false,
            use_saved: None,
            history: false,
            grant: false,
            file: None,
            digest: None,
            dim: 0,
            vocab: None,
            base_model: None,
            model_kind: None,
            tokenizer_kind: None,
            pooling: None,
            pad_id: None,
            max_tokens: None,
            query_prefix: None,
            passage_prefix: None,
            languages: None,
            clear: false,
            rerank: false,
            rerank_top: 50,
            allow_network: false,
            address: None,
            peer: None,
            share: false,
            listen: None,
            log: None,
            gitignore: false,
            rgyignore: false,
            no_symlinks: false,
            skip_remote_fs: false,
            exclude_profile: None,
            excludes: Vec::new(),
            lang_order: None,
            model: None,
            mcp: false,
            mcp_allow_roots: Vec::new(),
            mcp_profile: None,
            mcp_max_frame_bytes: None,
            mcp_max_inline_bytes: None,
            mcp_lock_config: false,
            mcp_no_adapters: false,
            mcp_redact_secrets: None,
            mcp_allow_sensitive_files: false,
            mcp_audit_log: None,
            mcp_timeout_ms: None,
            mcp_mem_limit: None,
            tv_dir: None,
            outline: false,
            member: None,
            json_paths: Vec::new(),
            filter: None,
            build_index: false,
            headers_only: false,
            multiline: false,
            multiline_dotall: false,
            max_per_file: None,
            omitted: None,
            max_file_size: None,
            max_files: None,
            max_matches: None,
            max_columns: None,
            from: None,
            limit_given: false,
        }
    }
}

/// Why the command line was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliError {
    /// An unknown option.
    UnknownOption(String),
    /// A flag that needs a value did not get one.
    MissingValue(&'static str),
    /// A value that is not a number.
    NotANumber(&'static str, String),
    /// Two modes were asked for at once.
    ConflictingModes,
    /// The command needs something it was not given.
    MissingArgument(&'static str),
    /// The help or the version was asked for.
    HelpRequested,
    VersionRequested,
}

const KNOWN_LONG_FLAGS: &[&str] = &[
    "root",
    "limit",
    "json",
    "index",
    "reindex",
    "count",
    "explain",
    "max-age",
    "threads",
    "pick",
    "fzf-binary",
    "fzf-arg",
    "no-preview",
    "daemon",
    "exact",
    "lexical",
    "semantic",
    "hybrid",
    "structured",
    "save",
    "saved",
    "use",
    "history",
    "yes",
    "file",
    "digest",
    "dim",
    "vocab",
    "base",
    "kind",
    "tokenizer",
    "pooling",
    "pad-id",
    "max-tokens",
    "query-prefix",
    "passage-prefix",
    "languages",
    "clear",
    "rerank",
    "no-rerank",
    "rerank-top",
    "allow-network",
    "address",
    "peer",
    "allow-share",
    "listen",
    "log",
    "gitignore",
    "rgyignore",
    "no-symlinks",
    "skip-remote-fs",
    "exclude-profile",
    "exclude",
    "lang-order",
    "model",
    "tv-dir",
    "multiline",
    "multiline-dotall",
    "max-per-file",
    "omitted",
    "max-file-size",
    "max-files",
    "max-matches",
    "max-columns",
    "from",
    "mcp",
    "mcp-allow-root",
    "mcp-profile",
    "mcp-max-frame-bytes",
    "mcp-max-inline-bytes",
    "mcp-lock-config",
    "mcp-no-adapters",
    "mcp-redact-secrets",
    "mcp-no-redact-secrets",
    "mcp-allow-sensitive-files",
    "mcp-audit-log",
    "mcp-timeout-ms",
    "mcp-mem-limit",
    "formats",
    "inspect",
    "outline",
    "extract",
    "member",
    "json-path",
    "cpu",
    "filter",
    "build-index",
    "headers-only",
    "doctor",
    "mcp-config",
    "help",
    "version",
];

fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().map(|c| c.to_ascii_lowercase()).collect();
    let b: Vec<char> = b.chars().map(|c| c.to_ascii_lowercase()).collect();
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr: Vec<usize> = alloc::vec![0; b.len() + 1];
    for (i, &ca) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (curr[j] + 1).min(prev[j + 1] + 1).min(prev[j] + cost);
        }
        core::mem::swap(&mut prev, &mut curr);
    }
    prev[b.len()]
}

/// Find the closest match for `needle` in `candidates` by case-insensitive edit distance.
pub fn suggest_closest<'a>(
    needle: &str,
    candidates: impl IntoIterator<Item = &'a str>,
) -> Option<&'a str> {
    if needle.is_empty() {
        return None;
    }
    let max_dist = if needle.len() <= 3 {
        1
    } else if needle.len() <= 6 {
        2
    } else {
        3
    };
    let mut best: Option<(&'a str, usize)> = None;
    for cand in candidates {
        let d = edit_distance(needle, cand);
        if d <= max_dist {
            let better = match best {
                None => true,
                Some((prev, pd)) => d < pd || (d == pd && (cand.len(), cand) < (prev.len(), prev)),
            };
            if better {
                best = Some((cand, d));
            }
        }
    }
    best.map(|(cand, _)| cand)
}

impl core::fmt::Display for CliError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::UnknownOption(o) => {
                write!(f, "unknown option {o}")?;
                if let Some(long) = o.strip_prefix("--")
                    && !long.is_empty()
                {
                    if SUBCOMMANDS.contains(&long) {
                        // A subcommand typed as a flag is the subcommand
                        // the user wanted: name it, and do not recommend
                        // the very spelling just rejected.
                        write!(f, " ('{long}' is a subcommand — use it without '--')")?;
                    } else if let Some(tip) =
                        suggest_closest(long, KNOWN_LONG_FLAGS.iter().copied())
                    {
                        write!(f, " (did you mean '--{tip}'?)")?;
                    }
                }
                Ok(())
            }
            Self::MissingValue(o) => write!(f, "{o} needs a value"),
            Self::NotANumber(o, v) => write!(f, "{o} needs a number, not {v:?}"),
            Self::ConflictingModes => f.write_str("only one retrieval mode may be asked for"),
            Self::MissingArgument(what) => write!(f, "{what} is missing"),
            Self::HelpRequested => f.write_str("help requested"),
            Self::VersionRequested => f.write_str("version requested"),
        }
    }
}

fn normalize_exclude_profile(value: &str) -> Result<String, CliError> {
    let trimmed = value.trim();
    if trimmed.eq_ignore_ascii_case("none") {
        Ok(String::from("none"))
    } else if trimmed.eq_ignore_ascii_case("dev") {
        Ok(String::from("dev"))
    } else if trimmed.eq_ignore_ascii_case("cloud") {
        Ok(String::from("cloud"))
    } else if trimmed.eq_ignore_ascii_case("all")
        || trimmed.eq_ignore_ascii_case("dev,cloud")
        || trimmed.eq_ignore_ascii_case("cloud,dev")
    {
        Ok(String::from("dev,cloud"))
    } else {
        Err(CliError::UnknownOption(alloc::format!(
            "--exclude-profile {value}"
        )))
    }
}

fn normalize_mcp_profile(value: &str) -> Result<String, CliError> {
    if value.trim().eq_ignore_ascii_case("full") {
        Ok(String::from("full"))
    } else if value.trim().eq_ignore_ascii_case("compact") {
        Ok(String::from("compact"))
    } else {
        Err(CliError::UnknownOption(alloc::format!(
            "--mcp-profile {value}"
        )))
    }
}

fn normalize_choice(flag: &str, value: &str, allowed: &[&str]) -> Result<String, CliError> {
    let trimmed = value.trim();
    for choice in allowed {
        if trimmed.eq_ignore_ascii_case(choice) {
            return Ok(String::from(*choice));
        }
    }
    Err(CliError::UnknownOption(alloc::format!("{flag} {value}")))
}

/// Try to parse local/custom model install flags at `args[*i]`. Returns `Ok(true)` if consumed.
fn try_parse_model_flag(args: &[String], i: &mut usize, opts: &mut Opts) -> Result<bool, CliError> {
    let take_str = |idx: &mut usize, flag: &'static str| -> Result<String, CliError> {
        *idx += 1;
        args.get(*idx).cloned().ok_or(CliError::MissingValue(flag))
    };
    match args[*i].as_str() {
        "--digest" => {
            opts.digest = Some(take_str(i, "--digest")?);
            Ok(true)
        }
        "--dim" => {
            let v = take_str(i, "--dim")?;
            opts.dim = v
                .parse::<u16>()
                .map_err(|_| CliError::NotANumber("--dim", v))?;
            Ok(true)
        }
        "--vocab" => {
            opts.vocab = Some(take_str(i, "--vocab")?);
            Ok(true)
        }
        "--base" => {
            opts.base_model = Some(take_str(i, "--base")?);
            Ok(true)
        }
        "--kind" => {
            let v = take_str(i, "--kind")?;
            opts.model_kind = Some(normalize_choice("--kind", &v, &["embedder", "reranker"])?);
            Ok(true)
        }
        "--tokenizer" => {
            let v = take_str(i, "--tokenizer")?;
            opts.tokenizer_kind = Some(normalize_choice(
                "--tokenizer",
                &v,
                &["unigram", "wordpiece"],
            )?);
            Ok(true)
        }
        "--pooling" => {
            let v = take_str(i, "--pooling")?;
            opts.pooling = Some(normalize_choice("--pooling", &v, &["mean", "cls"])?);
            Ok(true)
        }
        "--pad-id" => {
            let v = take_str(i, "--pad-id")?;
            opts.pad_id = Some(
                v.parse::<u32>()
                    .map_err(|_| CliError::NotANumber("--pad-id", v))?,
            );
            Ok(true)
        }
        "--max-tokens" => {
            let v = take_str(i, "--max-tokens")?;
            opts.max_tokens = Some(
                v.parse::<u32>()
                    .map_err(|_| CliError::NotANumber("--max-tokens", v))?,
            );
            Ok(true)
        }
        "--query-prefix" => {
            opts.query_prefix = Some(take_str(i, "--query-prefix")?);
            Ok(true)
        }
        "--passage-prefix" => {
            opts.passage_prefix = Some(take_str(i, "--passage-prefix")?);
            Ok(true)
        }
        "--languages" => {
            opts.languages = Some(take_str(i, "--languages")?);
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// Try to parse a shared `--mcp*` flag at `args[*i]`. Returns `Ok(true)` if consumed.
fn try_parse_mcp_flag(args: &[String], i: &mut usize, opts: &mut Opts) -> Result<bool, CliError> {
    match args[*i].as_str() {
        "--mcp" => {
            opts.mcp = true;
            Ok(true)
        }
        "--mcp-allow-root" => {
            *i += 1;
            let v = args
                .get(*i)
                .cloned()
                .ok_or(CliError::MissingValue("--mcp-allow-root"))?;
            opts.mcp_allow_roots.push(v);
            Ok(true)
        }
        "--mcp-profile" => {
            *i += 1;
            let v = args
                .get(*i)
                .cloned()
                .ok_or(CliError::MissingValue("--mcp-profile"))?;
            opts.mcp_profile = Some(normalize_mcp_profile(&v)?);
            Ok(true)
        }
        "--mcp-max-frame-bytes" => {
            *i += 1;
            let v = args
                .get(*i)
                .cloned()
                .ok_or(CliError::MissingValue("--mcp-max-frame-bytes"))?;
            opts.mcp_max_frame_bytes = Some(
                v.parse::<usize>()
                    .map_err(|_| CliError::NotANumber("--mcp-max-frame-bytes", v))?,
            );
            Ok(true)
        }
        "--mcp-max-inline-bytes" => {
            *i += 1;
            let v = args
                .get(*i)
                .cloned()
                .ok_or(CliError::MissingValue("--mcp-max-inline-bytes"))?;
            opts.mcp_max_inline_bytes = Some(
                v.parse::<usize>()
                    .map_err(|_| CliError::NotANumber("--mcp-max-inline-bytes", v))?,
            );
            Ok(true)
        }
        "--mcp-lock-config" => {
            opts.mcp_lock_config = true;
            Ok(true)
        }
        "--mcp-no-adapters" => {
            opts.mcp_no_adapters = true;
            Ok(true)
        }
        "--mcp-redact-secrets" => {
            opts.mcp_redact_secrets = Some(true);
            Ok(true)
        }
        "--mcp-no-redact-secrets" => {
            opts.mcp_redact_secrets = Some(false);
            Ok(true)
        }
        "--mcp-allow-sensitive-files" => {
            opts.mcp_allow_sensitive_files = true;
            Ok(true)
        }
        "--mcp-audit-log" => {
            *i += 1;
            opts.mcp_audit_log = Some(
                args.get(*i)
                    .cloned()
                    .ok_or(CliError::MissingValue("--mcp-audit-log"))?,
            );
            Ok(true)
        }
        "--mcp-timeout-ms" => {
            *i += 1;
            let v = args
                .get(*i)
                .cloned()
                .ok_or(CliError::MissingValue("--mcp-timeout-ms"))?;
            opts.mcp_timeout_ms = Some(
                v.parse::<u64>()
                    .map_err(|_| CliError::NotANumber("--mcp-timeout-ms", v))?,
            );
            Ok(true)
        }
        "--mcp-mem-limit" => {
            *i += 1;
            opts.mcp_mem_limit = Some(
                args.get(*i)
                    .cloned()
                    .ok_or(CliError::MissingValue("--mcp-mem-limit"))?,
            );
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// The commands that are recognised as the first argument.
const MCP_CONFIG_CLIENTS: &[&str] = &[
    "claude",
    "cursor",
    "vscode",
    "codex",
    "antigravity",
    "json",
    "toml",
    "all",
];

fn normalize_mcp_client(value: &str) -> Result<String, CliError> {
    let low = value.trim().to_ascii_lowercase();
    if MCP_CONFIG_CLIENTS.contains(&low.as_str()) {
        return Ok(low);
    }
    if let Some(tip) = suggest_closest(&low, MCP_CONFIG_CLIENTS.iter().copied()) {
        Err(CliError::UnknownOption(alloc::format!(
            "--mcp-config {value} (did you mean '{tip}'?)"
        )))
    } else {
        Err(CliError::UnknownOption(alloc::format!(
            "--mcp-config {value}"
        )))
    }
}

const SUBCOMMANDS: &[&str] = &[
    "sync",
    "status",
    "open",
    "key",
    "save",
    "saved",
    "history",
    "stars",
    "model",
    "serve",
    "mcp",
    "tv",
    "facts",
    "formats",
    "inspect",
    "outline",
    "extract",
    "preview",
    "doctor",
    "mcp-config",
];

/// The limit the CLI honours, on every route.
///
/// The limit is the caller's, but it is the same limit on both routes: the
/// daemon's reader clamps the request to the protocol's cap, and a local
/// route that honoured a bigger one would answer a question the daemon
/// answers differently — the same flag, the same tool, two answers. The
/// cap is the protocol's, so the two routes cannot drift apart again.
pub fn clamp_limit(limit: usize) -> usize {
    limit.min(rgy_proto::MAX_LIMIT)
}

/// Parse `30m` / `2h` / `7d` / `90s` / `1w` into seconds.
///
/// Bare numbers are seconds, so `--max-age 0` means "never reuse".
pub fn parse_age(s: &str) -> Option<u64> {
    let s = s.trim();
    let (digits, mult) = match s.as_bytes().last()? {
        b's' | b'S' => (&s[..s.len() - 1], 1u64),
        b'm' | b'M' => (&s[..s.len() - 1], 60),
        b'h' | b'H' => (&s[..s.len() - 1], 3600),
        b'd' | b'D' => (&s[..s.len() - 1], 86_400),
        b'w' | b'W' => (&s[..s.len() - 1], 604_800),
        _ => (s, 1),
    };
    digits
        .trim()
        .parse::<u64>()
        .ok()
        .map(|n| n.saturating_mul(mult))
}

/// Parse the command line.
///
/// `args` is the arguments **without** the program name.
pub fn parse(args: &[String]) -> Result<Command, CliError> {
    // The subcommand rule: only the FIRST argument can be one. The list is
    // the single source of truth, so a name is added in one place.
    if let Some(first) = args.first()
        && SUBCOMMANDS.contains(&first.as_str())
    {
        if first == "tv" {
            return parse_tv_subcommand(&args[1..]);
        }
        let which = match first.as_str() {
            "sync" => Subcommand::Sync,
            "status" => Subcommand::Status,
            "key" => Subcommand::Key,
            "save" => Subcommand::Save,
            "saved" => Subcommand::Saved,
            "history" => Subcommand::History,
            "stars" => Subcommand::Stars,
            "model" => Subcommand::Model,
            "serve" => Subcommand::Serve,
            "mcp" => Subcommand::Mcp,
            "formats" => Subcommand::Formats,
            "inspect" => Subcommand::Inspect,
            "outline" => Subcommand::Outline,
            "extract" => Subcommand::Extract,
            "preview" => Subcommand::Preview,
            "facts" => Subcommand::Facts,
            "doctor" => Subcommand::Doctor,
            "mcp-config" => Subcommand::McpConfig,
            _ => Subcommand::Open,
        };
        return parse_subcommand(args, which);
    }
    parse_search(args)
}

#[derive(Debug, Clone, Copy)]
enum Subcommand {
    Sync,
    Status,
    Open,
    Key,
    Save,
    Saved,
    History,
    Stars,
    Model,
    Serve,
    Mcp,
    Formats,
    Inspect,
    Outline,
    Extract,
    Preview,
    Facts,
    Doctor,
    McpConfig,
}

fn parse_tv_subcommand(rest: &[String]) -> Result<Command, CliError> {
    let Some(verb) = rest.first().map(String::as_str) else {
        return Err(CliError::HelpRequested);
    };
    let action = match verb {
        "build" => TvAction::Build,
        "search" => TvAction::Search,
        "update" => TvAction::Update,
        "inspect" => TvAction::Inspect,
        "compact" => TvAction::Compact,
        "seal" => TvAction::Seal,
        "hot-tail" | "hot_tail" => TvAction::HotTail,
        "-h" | "--help" | "help" => return Err(CliError::HelpRequested),
        other => {
            return Err(CliError::UnknownOption(alloc::format!(
                "`{other}` is not a tv action (expected build, search, update, inspect, compact, seal, or hot-tail)"
            )));
        }
    };
    Ok(Command::Tv {
        action,
        args: rest[1..].to_vec(),
    })
}

/// Parse the arguments after a subcommand.
fn parse_subcommand(args: &[String], which: Subcommand) -> Result<Command, CliError> {
    let mut opts = Opts::default();
    let mut rest: Vec<String> = Vec::new();
    let mut i = 1usize;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--root" => {
                i += 1;
                opts.root = args
                    .get(i)
                    .cloned()
                    .ok_or(CliError::MissingValue("--root"))?;
            }
            "--index" => {
                i += 1;
                opts.index = Some(
                    args.get(i)
                        .cloned()
                        .ok_or(CliError::MissingValue("--index"))?,
                );
            }
            "--limit" => {
                i += 1;
                let v = args
                    .get(i)
                    .cloned()
                    .ok_or(CliError::MissingValue("--limit"))?;
                opts.limit = v
                    .parse()
                    .map(clamp_limit)
                    .map_err(|_| CliError::NotANumber("--limit", v))?;
            }
            "--json" => opts.json = true,
            "--explain" => opts.explain = true,
            "--count" => opts.count = true,
            "--reindex" => opts.reindex = true,
            "--gitignore" => opts.gitignore = true,
            "--rgyignore" => opts.rgyignore = true,
            "--no-symlinks" => opts.no_symlinks = true,
            "--skip-remote-fs" => opts.skip_remote_fs = true,
            "--exclude-profile" => {
                i += 1;
                let v = args
                    .get(i)
                    .cloned()
                    .ok_or(CliError::MissingValue("--exclude-profile"))?;
                opts.exclude_profile = Some(normalize_exclude_profile(&v)?);
            }
            "--exclude" => {
                i += 1;
                opts.excludes.push(
                    args.get(i)
                        .cloned()
                        .ok_or(CliError::MissingValue("--exclude"))?,
                );
            }
            // The retrieval modes travel with the subcommands that answer a
            // query: `rgy saved run <name>` runs a search, and a search
            // may be lexical, semantic, hybrid or structured.
            "--exact" => opts.mode = Mode::Exact,
            "--lexical" => opts.mode = Mode::Lexical,
            "--semantic" => opts.mode = Mode::Semantic,
            "--hybrid" => opts.mode = Mode::Hybrid,
            "--structured" => opts.mode = Mode::Structured,
            // The consent: the install of a model is refused without it.
            "--yes" => opts.grant = true,
            "--file" => {
                i += 1;
                opts.file = Some(
                    args.get(i)
                        .cloned()
                        .ok_or(CliError::MissingValue("--file"))?,
                );
            }

            "--clear" => opts.clear = true,
            // The rerank tier: the design's flag, and how many of the top
            // candidates it may judge.
            "--rerank" => opts.rerank = true,
            "--no-rerank" => opts.rerank = false,
            "--rerank-top" => {
                i += 1;
                let v = args
                    .get(i)
                    .cloned()
                    .ok_or(CliError::MissingValue("--rerank-top"))?;
                opts.rerank_top = v
                    .parse::<u16>()
                    .map_err(|_| CliError::NotANumber("--rerank-top", v))?;
            }
            // The consent to reach the network, and the address of a peer.
            "--allow-network" => opts.allow_network = true,
            "--address" => {
                i += 1;
                opts.address = Some(
                    args.get(i)
                        .cloned()
                        .ok_or(CliError::MissingValue("--address"))?,
                );
            }
            // The consent to share or to accept documents, and the name
            // this machine answers to.
            "--allow-share" => opts.share = true,
            // The endpoint the resident server answers on.
            "--listen" => {
                i += 1;
                opts.listen = Some(
                    args.get(i)
                        .cloned()
                        .ok_or(CliError::MissingValue("--listen"))?,
                );
            }
            "--peer" => {
                i += 1;
                opts.peer = Some(
                    args.get(i)
                        .cloned()
                        .ok_or(CliError::MissingValue("--peer"))?,
                );
            }
            // Where the resident server's diagnostics go.
            "--log" => {
                i += 1;
                opts.log = Some(
                    args.get(i)
                        .cloned()
                        .ok_or(CliError::MissingValue("--log"))?,
                );
            }
            "--threads" => {
                i += 1;
                let v = args
                    .get(i)
                    .cloned()
                    .ok_or(CliError::MissingValue("--threads"))?;
                opts.threads = Some(
                    v.parse::<usize>()
                        .map_err(|_| CliError::NotANumber("--threads", v))?
                        .max(1),
                );
            }
            "--lang-order" => {
                i += 1;
                let v = args
                    .get(i)
                    .cloned()
                    .ok_or(CliError::MissingValue("--lang-order"))?;
                opts.lang_order = Some(v);
            }
            "--model" => {
                i += 1;
                let v = args
                    .get(i)
                    .cloned()
                    .ok_or(CliError::MissingValue("--model"))?;
                opts.model = Some(v);
            }
            "--tv-dir" => {
                i += 1;
                opts.tv_dir = Some(
                    args.get(i)
                        .cloned()
                        .ok_or(CliError::MissingValue("--tv-dir"))?,
                );
            }
            "--outline" => opts.outline = true,
            "--member" => {
                i += 1;
                opts.member = Some(
                    args.get(i)
                        .cloned()
                        .ok_or(CliError::MissingValue("--member"))?,
                );
            }
            "--json-path" => {
                i += 1;
                let v = args.get(i).ok_or(CliError::MissingValue("--json-path"))?;
                for part in v.split(',') {
                    let trimmed = part.trim();
                    if !trimmed.is_empty() {
                        opts.json_paths.push(String::from(trimmed));
                    }
                }
            }
            "--filter" => {
                i += 1;
                opts.filter = Some(
                    args.get(i)
                        .cloned()
                        .ok_or(CliError::MissingValue("--filter"))?,
                );
            }
            "--build-index" => opts.build_index = true,
            "--headers-only" => opts.headers_only = true,
            "-h" | "--help" => return Err(CliError::HelpRequested),
            "-V" | "--version" => return Err(CliError::VersionRequested),
            _ if try_parse_model_flag(args, &mut i, &mut opts)? => {}
            _ if try_parse_mcp_flag(args, &mut i, &mut opts)? => {}
            other if other.starts_with('-') => {
                return Err(CliError::UnknownOption(String::from(other)));
            }
            other => rest.push(String::from(other)),
        }
        i += 1;
    }
    match which {
        Subcommand::Mcp => {
            opts.mcp = true;
            Ok(Command::Mcp { opts })
        }
        Subcommand::Sync => {
            // `rgy sync` builds the index; `rgy sync export` and `rgy sync
            // import` are the exchange.
            let action = match rest.first().map(|s| s.as_str()) {
                Some("export") => SyncAction::Export,
                Some("import") => SyncAction::Import,
                Some("serve") => SyncAction::Serve,
                Some("pull") => SyncAction::Pull,
                Some(other) => {
                    return Err(CliError::UnknownOption(alloc::format!(
                        "`{other}` is not a sync action"
                    )));
                }
                None => SyncAction::Build,
            };
            Ok(Command::Sync { action, opts })
        }
        Subcommand::Status => Ok(Command::Status { opts }),
        // The resident retrieval: no question of its own -- the questions
        // arrive on stdin, one line each.
        Subcommand::Serve => Ok(Command::Serve { opts }),
        Subcommand::Open => {
            let id = rest
                .first()
                .and_then(|s| s.parse::<u64>().ok())
                .ok_or(CliError::MissingArgument("the result id"))?;
            Ok(Command::Open { id, opts })
        }
        Subcommand::Key => {
            // `rgy key` reports and `rgy key init` creates. The action is
            // the SECOND word, because the first one is the command.
            let init = rest.first().map(|s| s.as_str()) == Some("init");
            Ok(Command::Key { init, opts })
        }
        Subcommand::Save => {
            // The name is the first word after the command, and the query
            // is the REST: a query is made of words, and a query of two
            // words must not be truncated to one.
            let name = rest.first().cloned().ok_or(CliError::MissingArgument(
                "the name to save the query under",
            ))?;
            let query = rest[1..].join(" ");
            if query.is_empty() {
                return Err(CliError::MissingArgument("the query to save"));
            }
            Ok(Command::Save { name, query, opts })
        }
        Subcommand::Saved => {
            // `rgy saved` lists, `rgy saved run <name>` runs one and
            // `rgy saved rm <name>` removes one.
            let (action, name) = match rest.first().map(|s| s.as_str()) {
                Some("run") => (SavedAction::Run, rest.get(1).cloned().unwrap_or_default()),
                Some("rm") => (
                    SavedAction::Remove,
                    rest.get(1).cloned().unwrap_or_default(),
                ),
                Some(other) => {
                    return Err(CliError::UnknownOption(alloc::format!(
                        "`{other}` is not a saved-search action"
                    )));
                }
                None => (SavedAction::List, String::new()),
            };
            if action != SavedAction::List && name.is_empty() {
                return Err(CliError::MissingArgument("the name of the saved search"));
            }
            Ok(Command::Saved { action, name, opts })
        }
        Subcommand::History => Ok(Command::History {
            limit: opts.limit,
            clear: opts.clear,
            opts,
        }),
        Subcommand::Stars => {
            // `rgy stars` lists, `rgy stars add <path>` stars one and
            // `rgy stars rm <path>` takes the star away.
            let (action, path) = match rest.first().map(|s| s.as_str()) {
                Some("add") => (StarsAction::Add, rest.get(1).cloned().unwrap_or_default()),
                Some("rm") | Some("remove") => (
                    StarsAction::Remove,
                    rest.get(1).cloned().unwrap_or_default(),
                ),
                Some("list") => (StarsAction::List, String::new()),
                Some(other) => {
                    return Err(CliError::UnknownOption(alloc::format!(
                        "`{other}` is not a stars action"
                    )));
                }
                None => (StarsAction::List, String::new()),
            };
            if action != StarsAction::List && path.is_empty() {
                return Err(CliError::MissingArgument("the path to star"));
            }
            Ok(Command::Stars { action, path, opts })
        }
        Subcommand::Model => {
            // `rgy model` lists, `rgy model install <id>` installs and
            // `rgy model rm <id>` removes.
            let (action, id) = match rest.first().map(|s| s.as_str()) {
                Some("install") => (
                    ModelAction::Install,
                    rest.get(1).cloned().unwrap_or_default(),
                ),
                Some("rm") | Some("remove") => (
                    ModelAction::Remove,
                    rest.get(1).cloned().unwrap_or_default(),
                ),
                Some(other) => {
                    return Err(CliError::UnknownOption(alloc::format!(
                        "`{other}` is not a model action"
                    )));
                }
                None => (ModelAction::List, String::new()),
            };
            if action != ModelAction::List && id.is_empty() {
                return Err(CliError::MissingArgument("the model's id"));
            }
            Ok(Command::Model {
                action,
                id,
                grant: opts.grant,
                opts,
            })
        }
        Subcommand::Formats => Ok(Command::Formats {
            query: rest.first().cloned(),
            opts,
        }),
        Subcommand::Inspect => {
            let path = rest
                .first()
                .cloned()
                .ok_or(CliError::MissingArgument("the file to inspect"))?;
            Ok(Command::Inspect {
                outline: opts.outline,
                path,
                opts,
            })
        }
        Subcommand::Outline => {
            let path = rest
                .first()
                .cloned()
                .ok_or(CliError::MissingArgument("the file to outline"))?;
            Ok(Command::Outline { path, opts })
        }
        Subcommand::Extract => {
            let path = rest
                .first()
                .cloned()
                .ok_or(CliError::MissingArgument("the file to extract"))?;
            let member = opts.member.clone();
            Ok(Command::Extract { path, member, opts })
        }
        Subcommand::Preview => {
            let path = rest
                .first()
                .cloned()
                .ok_or(CliError::MissingArgument("the file to preview"))?;
            Ok(Command::Preview { path, opts })
        }
        Subcommand::Facts => {
            let path = rest.first().cloned().unwrap_or_else(|| opts.root.clone());
            Ok(Command::Facts { path, opts })
        }
        Subcommand::Doctor => Ok(Command::Doctor { opts }),
        Subcommand::McpConfig => {
            let client = match rest.first() {
                Some(raw) => normalize_mcp_client(raw)?,
                None => String::from("all"),
            };
            Ok(Command::McpConfig { client, opts })
        }
    }
}

/// Parse the search path: the flags the tool already had, plus the retrieval
/// modes.
fn parse_search(args: &[String]) -> Result<Command, CliError> {
    let mut opts = Opts::default();
    let mut query = String::new();
    let mut mode: Option<Mode> = None;
    let mut formats_flag = false;
    let mut doctor_flag = false;
    let mut inspect_path: Option<String> = None;
    let mut outline_path: Option<String> = None;
    let mut extract_path: Option<String> = None;
    let mut mcp_config_client: Option<String> = None;
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--root" => {
                i += 1;
                opts.root = args
                    .get(i)
                    .cloned()
                    .ok_or(CliError::MissingValue("--root"))?;
            }
            "--limit" => {
                i += 1;
                let v = args
                    .get(i)
                    .cloned()
                    .ok_or(CliError::MissingValue("--limit"))?;
                opts.limit = v
                    .parse()
                    .map(clamp_limit)
                    .map_err(|_| CliError::NotANumber("--limit", v))?;
                opts.limit_given = true;
            }
            "--max-files" => {
                i += 1;
                let v = args
                    .get(i)
                    .cloned()
                    .ok_or(CliError::MissingValue("--max-files"))?;
                opts.max_files = Some(
                    v.parse()
                        .map_err(|_| CliError::NotANumber("--max-files", v))?,
                );
            }
            "--max-matches" => {
                i += 1;
                let v = args
                    .get(i)
                    .cloned()
                    .ok_or(CliError::MissingValue("--max-matches"))?;
                opts.max_matches = Some(
                    v.parse()
                        .map_err(|_| CliError::NotANumber("--max-matches", v))?,
                );
            }
            "--max-columns" => {
                i += 1;
                let v = args
                    .get(i)
                    .cloned()
                    .ok_or(CliError::MissingValue("--max-columns"))?;
                opts.max_columns = Some(
                    v.parse()
                        .map_err(|_| CliError::NotANumber("--max-columns", v))?,
                );
            }
            "--from" => {
                i += 1;
                let v = args.get(i).ok_or(CliError::MissingValue("--from"))?;
                opts.from = Some(Cursor::parse(v).ok_or(CliError::MissingArgument(
                    "--from takes the position a cut listing printed",
                ))?);
            }
            "--max-file-size" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or(CliError::MissingValue("--max-file-size"))?;
                opts.max_file_size = Some(parse_file_size(v).ok_or(CliError::MissingArgument(
                    "--max-file-size takes a size such as 50M",
                ))?);
            }
            "--omitted" => {
                i += 1;
                let v = args.get(i).ok_or(CliError::MissingValue("--omitted"))?;
                opts.omitted = Some(OmittedTo::parse(v).ok_or(CliError::MissingArgument(
                    "--omitted takes stderr, stdout or off",
                ))?);
            }
            "--max-per-file" => {
                i += 1;
                let v = args
                    .get(i)
                    .cloned()
                    .ok_or(CliError::MissingValue("--max-per-file"))?;
                opts.max_per_file = Some(
                    v.parse()
                        .map(clamp_limit)
                        .map_err(|_| CliError::NotANumber("--max-per-file", v))?,
                );
            }
            "--index" => {
                i += 1;
                opts.index = Some(
                    args.get(i)
                        .cloned()
                        .ok_or(CliError::MissingValue("--index"))?,
                );
            }
            "--max-age" => {
                i += 1;
                let v = args
                    .get(i)
                    .cloned()
                    .ok_or(CliError::MissingValue("--max-age"))?;
                opts.max_age = Some(parse_age(&v).ok_or(CliError::NotANumber("--max-age", v))?);
            }
            // The rerank tier: the design's flag, and how many of the top
            // candidates it may judge.
            "--rerank" => opts.rerank = true,
            "--no-rerank" => opts.rerank = false,
            "--rerank-top" => {
                i += 1;
                let v = args
                    .get(i)
                    .cloned()
                    .ok_or(CliError::MissingValue("--rerank-top"))?;
                opts.rerank_top = v
                    .parse::<u16>()
                    .map_err(|_| CliError::NotANumber("--rerank-top", v))?;
            }
            "--threads" => {
                i += 1;
                let v = args
                    .get(i)
                    .cloned()
                    .ok_or(CliError::MissingValue("--threads"))?;
                opts.threads = Some(
                    v.parse::<usize>()
                        .map_err(|_| CliError::NotANumber("--threads", v))?
                        .max(1),
                );
            }
            "--lang-order" => {
                i += 1;
                let v = args
                    .get(i)
                    .cloned()
                    .ok_or(CliError::MissingValue("--lang-order"))?;
                opts.lang_order = Some(v);
            }
            "--model" => {
                i += 1;
                let v = args
                    .get(i)
                    .cloned()
                    .ok_or(CliError::MissingValue("--model"))?;
                opts.model = Some(v);
            }
            "--tv-dir" => {
                i += 1;
                opts.tv_dir = Some(
                    args.get(i)
                        .cloned()
                        .ok_or(CliError::MissingValue("--tv-dir"))?,
                );
            }
            "--formats" => formats_flag = true,
            "--doctor" => doctor_flag = true,
            "--inspect" => {
                i += 1;
                inspect_path = Some(
                    args.get(i)
                        .cloned()
                        .ok_or(CliError::MissingValue("--inspect"))?,
                );
            }
            "--outline" => {
                if inspect_path.is_some() || args.get(i + 1).is_none_or(|n| n.starts_with('-')) {
                    opts.outline = true;
                } else {
                    i += 1;
                    outline_path = Some(
                        args.get(i)
                            .cloned()
                            .ok_or(CliError::MissingValue("--outline"))?,
                    );
                }
            }
            "--extract" => {
                i += 1;
                extract_path = Some(
                    args.get(i)
                        .cloned()
                        .ok_or(CliError::MissingValue("--extract"))?,
                );
            }
            "--member" => {
                i += 1;
                opts.member = Some(
                    args.get(i)
                        .cloned()
                        .ok_or(CliError::MissingValue("--member"))?,
                );
            }
            "--json-path" => {
                i += 1;
                let v = args.get(i).ok_or(CliError::MissingValue("--json-path"))?;
                for part in v.split(',') {
                    let trimmed = part.trim();
                    if !trimmed.is_empty() {
                        opts.json_paths.push(String::from(trimmed));
                    }
                }
            }
            "--mcp-config" => {
                if let Some(next) = args.get(i + 1)
                    && !next.starts_with('-')
                {
                    i += 1;
                    mcp_config_client = Some(normalize_mcp_client(next)?);
                } else {
                    mcp_config_client = Some(String::from("all"));
                }
            }
            "--fzf-binary" => {
                i += 1;
                opts.fzf_binary = Some(
                    args.get(i)
                        .cloned()
                        .ok_or(CliError::MissingValue("--fzf-binary"))?,
                );
            }
            "--fzf-arg" => {
                i += 1;
                opts.fzf_arg.push(
                    args.get(i)
                        .cloned()
                        .ok_or(CliError::MissingValue("--fzf-arg"))?,
                );
            }
            "--reindex" => opts.reindex = true,
            "--gitignore" => opts.gitignore = true,
            "--rgyignore" => opts.rgyignore = true,
            "--no-symlinks" => opts.no_symlinks = true,
            "--skip-remote-fs" => opts.skip_remote_fs = true,
            "--exclude-profile" => {
                i += 1;
                let v = args
                    .get(i)
                    .cloned()
                    .ok_or(CliError::MissingValue("--exclude-profile"))?;
                opts.exclude_profile = Some(normalize_exclude_profile(&v)?);
            }
            "--exclude" => {
                i += 1;
                opts.excludes.push(
                    args.get(i)
                        .cloned()
                        .ok_or(CliError::MissingValue("--exclude"))?,
                );
            }
            "--count" => opts.count = true,
            "--json" => opts.json = true,
            "--explain" => opts.explain = true,
            "--pick" => opts.pick = true,
            "--no-preview" => opts.no_preview = true,
            "--daemon" => opts.daemon = true,
            "-U" | "--multiline" => opts.multiline = true,
            "--multiline-dotall" => {
                opts.multiline = true;
                opts.multiline_dotall = true;
            }
            "--save" => {
                i += 1;
                let name = args
                    .get(i)
                    .cloned()
                    .ok_or(CliError::MissingValue("--save"))?;
                if !crate::saved::name_is_usable(&name) {
                    return Err(CliError::MissingValue("--save"));
                }
                opts.save = Some(name);
            }
            "--saved" => opts.saved = true,
            "--use" => {
                i += 1;
                opts.use_saved = Some(
                    args.get(i)
                        .cloned()
                        .ok_or(CliError::MissingValue("--use"))?,
                );
            }
            "--history" => opts.history = true,
            "--exact" | "--lexical" | "--semantic" | "--hybrid" | "--structured" => {
                let asked = match args[i].as_str() {
                    "--exact" => Mode::Exact,
                    "--lexical" => Mode::Lexical,
                    "--semantic" => Mode::Semantic,
                    "--structured" => Mode::Structured,
                    _ => Mode::Hybrid,
                };
                if mode.is_some_and(|m| m != asked) {
                    return Err(CliError::ConflictingModes);
                }
                mode = Some(asked);
            }
            "-h" | "--help" => return Err(CliError::HelpRequested),
            "-V" | "--version" => return Err(CliError::VersionRequested),
            _ if try_parse_model_flag(args, &mut i, &mut opts)? => {}
            _ if try_parse_mcp_flag(args, &mut i, &mut opts)? => {}
            other if other.starts_with('-') => {
                return Err(CliError::UnknownOption(String::from(other)));
            }
            other => {
                if !query.is_empty() {
                    query.push(' ');
                }
                query.push_str(other);
            }
        }
        i += 1;
    }
    opts.mode = mode.unwrap_or(Mode::Auto);
    if doctor_flag {
        return Ok(Command::Doctor { opts });
    }
    if formats_flag {
        let q = if query.is_empty() { None } else { Some(query) };
        return Ok(Command::Formats { query: q, opts });
    }
    if let Some(client) = mcp_config_client {
        return Ok(Command::McpConfig { client, opts });
    }
    if let Some(path) = inspect_path {
        return Ok(Command::Inspect {
            outline: opts.outline,
            path,
            opts,
        });
    }
    if let Some(path) = outline_path {
        return Ok(Command::Outline { path, opts });
    }
    if let Some(path) = extract_path {
        let member = opts.member.clone();
        return Ok(Command::Extract { path, member, opts });
    }
    if opts.mcp {
        return Ok(Command::Mcp { opts });
    }
    Ok(Command::Search { query, opts })
}

/// The usage text.
///
/// A function and not a literal, so that a test can read it. The binary
/// prints this and nothing else: two help texts would drift, and a help
/// that lies about a flag is worse than no help.
pub fn usage() -> String {
    String::from(
        "searchctl [options] <query>\n\
         \n\
         commands:\n  \
           sync                    build or refresh the index\n  \
           status                  report the index's freshness and coverage\n  \
           open <id>               open the result with that id\n  \
           key [init]              the index's key: report it, or create one\n  \
           save <name> <query>     save a query under a name\n  \
           saved [run|rm] <name>   the saved searches: list, run, remove\n  \
           history [--clear]       the remembered queries (opt-in)\n  \
           stars [list|add|rm]     the starred files the launcher always puts first\n  \
           model [install|rm]      the models: list, install (registry or --file <onnx>), remove\n  \
           mcp / --mcp             run hardened MCP stdio server (embedded rgx + rgy)\n  \
           mcp-config [client]     print MCP config for claude, cursor, vscode, codex, antigravity, or all\n  \
           formats [query]         list embedded rgx format adapters and extensions\n  \
           inspect <file>          report claimed adapters, filter facts, and preview (--outline for TOC)\n  \
           outline <file>          print structural outline / TOC for a file\n  \
           extract <file>          print extracted searchable text (--member <substr>, --json-path <ptr>)\n  \
           preview <file>          print the head of a file as plain lines (the picker's preview)\n  \
           facts [path]            inspect or query metadata facts (--filter <expr>, --build-index, --headers-only)\n  \
           doctor                  report version, SIMD CPU tier, adapters, index, daemon, and optional tools\n  \
           tv <build|search|update|inspect|compact|seal|hot-tail>  manage and search prepared TV pack stores\n\
         \n\
         options:\n  \
           --root <dir>       tree to index (default: .)\n  \
           --limit <n>        max hits (default: 50; capped at 100 000)\n  \
           --max-per-file <n> matching lines printed per file (default: 5)\n  \
           --max-files <n>    stop a content search after this many matching files (default: 1000)\n  \
           --max-matches <n>  stop a content search after this many matches (default: 10000)\n  \
           --max-columns <n>  show a wider line as snippets around its matches (default: 200)\n  \
           --from <pos>       continue a cut listing from the position it printed\n  \
           --max-file-size <s> largest file a content search reads, e.g. 50M (default: 1M)\n  \
           --omitted <where>  report what the listing left out: stderr (default), stdout, off\n  \
                              (searchctl.conf sets defaults for all of these but --from)\n  \
           --threads <n>      workers for the scan and the query\n                \
           (default: 4 for the scan, the machine's cores for the query;\n    \
           RGY_NUM_THREADS sets both)\n  \
           --json             one JSON object per hit\n  \
           --count            print the match count, not the ranked hits\n  \
           --explain           report the query plan on stderr\n  \
           --index <file>     reuse/persist an index (default: cache dir)\n  \
           --reindex          rebuild even if a usable index exists\n  \
           --gitignore        respect .gitignore files when scanning\n  \
           --rgyignore        respect .rgyignore files when scanning\n  \
           --no-symlinks      skip symlink entries during directory scanning\n  \
           --skip-remote-fs   do not descend into remote/FUSE cloud mounts on Linux\n  \
           --exclude-profile <p>  exclusion profile (none, dev, cloud, dev,cloud, all)\n  \
           --exclude <pat>    exclude gitignore-style pattern (repeatable)\n  \
           --max-age <dur>    rebuild an index older than this (default 30m; 0 = never reuse)\n  \
           --pick             hand the results to a picker (fzf) and print the choice\n  \
           --fzf-binary <p>   the picker to run (default: the first of fzf or sk on PATH)\n  \
           --fzf-arg <arg>    one argument for the picker, repeatable\n  \
           --no-preview       do not give fzf a default --preview pane\n  \
           --daemon           ask the running searchd, not the local index\n  \
           -U, --multiline    enable multiline content regex search across newlines\n  \
           --multiline-dotall allow '.' to match newlines (implies --multiline)\n  \
           --tv-dir <dir>     use a prepared TV pack store for content queries / MCP\n  \
           --listen <ep>      the resident server's endpoint (uds:<path>, pipe:<name>)\n  \
           --log <file>       where the resident server's diagnostics go\n  \
           --exact            exact retrieval only\n  \
           --lexical          lexical (BM25) retrieval only\n  \
           --semantic         semantic (dense) retrieval only\n  \
           --hybrid           lexical and semantic, fused\n  \
           --structured       the knowledge index: defines, references, imports\n  \
           --rerank           rerank the top candidates with a cross-encoder\n  \
           --rerank-top <n>   how many of the top candidates to rerank (default 50)\n  \
           --save <name>      save the query under that name\n  \
           --saved            list the saved searches\n  \
           --use <name>       run the query saved under that name\n  \
           --history          remember the query locally (off by default)\n  \
           --mcp              run Security 3-Lite MCP server on stdio\n  \
           --mcp-profile <p>  MCP tool exposure profile (full, compact)\n  \
           --mcp-allow-root <d>  allow an additional confined root (repeatable)\n  \
           --mcp-lock-config  block runtime MCP policy changes\n  \
           --mcp-mem-limit <s>  elastic RAM budget (auto, <N>%, <N>M|G, unlimited)\n  \
           --mcp-timeout-ms <n>  per-call MCP timeout in milliseconds\n  \
           --mcp-audit-log <f>   append JSONL security audit log to <f>\n  \
           --mcp-max-frame-bytes <n>  cap a single MCP frame's size\n  \
           --mcp-max-inline-bytes <n> cap inline content returned by a tool\n  \
           --mcp-no-adapters    do not expose the document adapters over MCP\n  \
           --mcp-redact-secrets redact secrets in tool output (default)\n  \
           --mcp-no-redact-secrets  do not redact secrets in tool output\n  \
           --mcp-allow-sensitive-files  allow reading files the policy marks sensitive\n  \
           --file <onnx>      local model weights for `model install` (no network)\n  \
           --vocab <tok>      tokenizer file (`tokenizer.json`/`vocab.txt`) for `model install`\n  \
           --base <id>        inherit tokenizer/pooling/prefixes from a cataloged model\n  \
           --digest <sha>     expected SHA-256 of the weights (verified before install)\n  \
           --dim <n>          embedding dimension\n  \
           --kind <k>         model kind: embedder or reranker\n  \
           --tokenizer <k>    tokenizer kind: unigram or wordpiece\n  \
           --pooling <k>      pooling: mean or cls\n  \
           --pad-id <n>       padding token id\n  \
           --max-tokens <n>   max tokens per input\n  \
           --query-prefix <s>   prefix prepended to queries\n  \
           --passage-prefix <s> prefix prepended to passages\n  \
           --languages <csv>  languages the model covers (e.g. pt,en)\n  \
           --yes              grant the model install (consent; refused without it)\n  \
           --allow-network    consent to reach the network (model registry)\n  \
           --allow-share      consent to share this machine's index with a peer\n  \
           --address <ep>     the endpoint a peer reaches this machine on\n  \
           --peer <ep>        a peer's endpoint to query or share with\n  \
           --no-rerank        do not rerank (overrides --rerank)\n  \
           -h, --help         this text\n  \
           -V, --version      the version\n\
         \n\
         The default picker is fzf or sk: they are the two that read a list\n\
         separated by NUL. A picker named with --fzf-binary that cannot read\n\
         one (peco, fz) gets the list one path per line.\n\
         \n\
         A command is recognised only as the FIRST argument: `rgy status` is the\n\
         status command, and `rgy --root . status` is a search for the word\n\
         \"status\".\n\
         \n\
         exit codes: 0 = matches, 1 = no matches, 2 = error (usage or I/O),\n\
         3 = a structured or retrieval mode failed.\n\
         \n\
         query: name tokens (bare=fuzzy, 'x exact, ^x prefix, x$ suffix,\n\
         !x negate) + zen-rs filters (ext: dir: type: size: re:),\n\
         | alternates, * and ? glob the whole path.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| String::from(*s)).collect()
    }

    #[test]
    fn a_subcommand_is_recognised_only_as_the_first_argument() {
        match parse(&args(&["status"])).unwrap() {
            Command::Status { .. } => {}
            other => panic!("{other:?}"),
        }
        match parse(&args(&["sync"])).unwrap() {
            Command::Sync { .. } => {}
            other => panic!("{other:?}"),
        }
        match parse(&args(&["open", "42"])).unwrap() {
            Command::Open { id, .. } => assert_eq!(id, 42),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn preview_takes_a_file_and_pick_can_opt_out_of_the_pane() {
        match parse(&args(&["preview", "notes.txt"])).unwrap() {
            Command::Preview { path, .. } => assert_eq!(path, "notes.txt"),
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            parse(&args(&["preview"])),
            Err(CliError::MissingArgument(_))
        ));
        match parse(&args(&["--pick", "--no-preview", "invoice"])).unwrap() {
            Command::Search { opts, .. } => {
                assert!(opts.pick);
                assert!(opts.no_preview);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn stars_lists_adds_and_removes() {
        match parse(&args(&["stars"])).unwrap() {
            Command::Stars { action, path, .. } => {
                assert_eq!(action, StarsAction::List);
                assert!(path.is_empty());
            }
            other => panic!("{other:?}"),
        }
        match parse(&args(&["stars", "add", "C:/notes/todo.md"])).unwrap() {
            Command::Stars { action, path, .. } => {
                assert_eq!(action, StarsAction::Add);
                assert_eq!(path, "C:/notes/todo.md");
            }
            other => panic!("{other:?}"),
        }
        match parse(&args(&["stars", "rm", "C:/notes/todo.md"])).unwrap() {
            Command::Stars { action, path, .. } => {
                assert_eq!(action, StarsAction::Remove);
                assert_eq!(path, "C:/notes/todo.md");
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            parse(&args(&["stars", "add"])),
            Err(CliError::MissingArgument(_))
        ));
        assert!(matches!(
            parse(&args(&["stars", "banana"])),
            Err(CliError::UnknownOption(_))
        ));
    }

    #[test]
    fn a_flag_before_the_word_keeps_it_a_search() {
        match parse(&args(&["--root", ".", "status"])).unwrap() {
            Command::Search { query, .. } => assert_eq!(query, "status"),
            other => panic!("{other:?}"),
        }
        match parse(&args(&["invoice", "status"])).unwrap() {
            Command::Search { query, .. } => assert_eq!(query, "invoice status"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn max_per_file_takes_a_number() {
        match parse(&args(&["grep:x"])).unwrap() {
            Command::Search { opts, .. } => assert_eq!(opts.max_per_file, None),
            other => panic!("{other:?}"),
        }
        match parse(&args(&["--max-per-file", "40", "grep:x"])).unwrap() {
            Command::Search { opts, .. } => assert_eq!(opts.max_per_file, Some(40)),
            other => panic!("{other:?}"),
        }
        assert!(parse(&args(&["--max-per-file", "x", "grep:x"])).is_err());
    }

    #[test]
    fn a_flag_wins_over_the_conf_and_the_conf_over_the_default() {
        let (conf, problems) = Conf::parse(
            "# mine\nlimit = 20\r\nmax-per-file=3\nomitted = stdout\nmax-file-size = 50M\n",
        );
        assert!(problems.is_empty(), "{problems:?}");
        let read = |a: &[&str]| match parse(&args(a)).unwrap() {
            Command::Search { mut opts, .. } => {
                conf.apply(&mut opts);
                (
                    opts.limit,
                    opts.max_per_file,
                    opts.omitted,
                    opts.max_file_size,
                )
            }
            other => panic!("{other:?}"),
        };
        assert_eq!(
            read(&["grep:x"]),
            (20, Some(3), Some(OmittedTo::Stdout), Some(50 << 20))
        );
        assert_eq!(
            read(&[
                "--limit",
                "50",
                "--max-per-file",
                "9",
                "--omitted",
                "off",
                "--max-file-size",
                "64k",
                "grep:x"
            ]),
            (50, Some(9), Some(OmittedTo::Off), Some(64 << 10))
        );
        assert!(parse(&args(&["--omitted", "maybe", "grep:x"])).is_err());
    }

    #[test]
    fn a_cursor_reads_what_a_listing_prints() {
        assert_eq!(
            Cursor::parse("50"),
            Some(Cursor {
                file: 50,
                skip: 0,
                stamp: None
            })
        );
        assert_eq!(
            Cursor::parse("812:40@17"),
            Some(Cursor {
                file: 812,
                skip: 40,
                stamp: Some(17)
            })
        );
        assert_eq!(Cursor::parse("a"), None);
        assert_eq!(Cursor::parse("1:"), None);
        let (conf, problems) = Conf::parse("max-files = 9\nmax-matches = 8\nmax-columns = 7\n");
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(
            (conf.max_files, conf.max_matches, conf.max_columns),
            (Some(9), Some(8), Some(7))
        );
    }

    #[test]
    fn a_bad_conf_line_is_named_and_the_rest_is_kept() {
        let (conf, problems) = Conf::parse("limit = many\ncolour = red\nnonsense\nomitted = off\n");
        assert_eq!(problems.len(), 3, "{problems:?}");
        assert_eq!(
            conf,
            Conf {
                omitted: Some(OmittedTo::Off),
                ..Conf::default()
            }
        );
    }

    #[test]
    fn a_search_keeps_the_existing_flags() {
        match parse(&args(&[
            "--root", "/tmp", "--limit", "7", "--json", "invoice",
        ]))
        .unwrap()
        {
            Command::Search { query, opts } => {
                assert_eq!(query, "invoice");
                assert_eq!(opts.root, "/tmp");
                assert_eq!(opts.limit, 7);
                assert!(opts.json);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn walk_exclusion_flags_are_parsed_in_search_and_sync() {
        match parse(&args(&[
            "--rgyignore",
            "--no-symlinks",
            "--exclude",
            "*.sync_*.db",
            "--exclude",
            "links/",
            "report",
        ]))
        .unwrap()
        {
            Command::Search { query, opts } => {
                assert_eq!(query, "report");
                assert!(opts.rgyignore);
                assert!(opts.no_symlinks);
                assert_eq!(opts.excludes, ["*.sync_*.db", "links/"]);
            }
            other => panic!("{other:?}"),
        }
        match parse(&args(&[
            "sync",
            "--no-symlinks",
            "--rgyignore",
            "--exclude",
            "*.tmp",
        ]))
        .unwrap()
        {
            Command::Sync { opts, .. } => {
                assert!(opts.rgyignore);
                assert!(opts.no_symlinks);
                assert_eq!(opts.excludes, ["*.tmp"]);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_mode_flags_are_recorded() {
        for (flag, mode) in [
            ("--exact", Mode::Exact),
            ("--lexical", Mode::Lexical),
            ("--semantic", Mode::Semantic),
            ("--hybrid", Mode::Hybrid),
        ] {
            match parse(&args(&[flag, "x"])).unwrap() {
                Command::Search { opts, .. } => assert_eq!(opts.mode, mode),
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn two_modes_at_once_are_refused() {
        assert_eq!(
            parse(&args(&["--exact", "--semantic", "x"])),
            Err(CliError::ConflictingModes)
        );
        // The same mode twice is not a conflict.
        assert!(parse(&args(&["--exact", "--exact", "x"])).is_ok());
    }

    #[test]
    fn an_unknown_option_is_refused() {
        assert_eq!(
            parse(&args(&["--nope"])),
            Err(CliError::UnknownOption("--nope".into()))
        );
    }

    #[test]
    fn a_flag_without_its_value_is_refused() {
        assert_eq!(
            parse(&args(&["--root"])),
            Err(CliError::MissingValue("--root"))
        );
        assert_eq!(
            parse(&args(&["--limit"])),
            Err(CliError::MissingValue("--limit"))
        );
    }

    #[test]
    fn a_value_that_is_not_a_number_is_refused() {
        assert!(matches!(
            parse(&args(&["--limit", "many"])),
            Err(CliError::NotANumber("--limit", _))
        ));
    }

    #[test]
    fn an_open_without_an_id_is_refused() {
        assert_eq!(
            parse(&args(&["open"])),
            Err(CliError::MissingArgument("the result id"))
        );
        assert!(matches!(
            parse(&args(&["open", "not-a-number"])),
            Err(CliError::MissingArgument("the result id"))
        ));
    }

    /// The daemon says where its diagnostics go.
    ///
    /// A daemon that answers on a socket has no terminal to write to: a
    /// diagnostic written to a handle that is not there is a diagnostic
    /// that is lost, and a lost diagnostic is how a daemon dies quietly.
    #[test]
    fn the_daemon_names_where_its_diagnostics_go() {
        match parse(&args(&["serve", "--log", "/tmp/rgy-serve.log"])) {
            Ok(Command::Serve { opts }) => {
                assert_eq!(opts.log.as_deref(), Some("/tmp/rgy-serve.log"));
            }
            other => panic!("the serve command did not carry the log: {other:?}"),
        }
    }

    #[test]
    fn a_log_without_its_name_is_refused() {
        assert_eq!(
            parse(&args(&["serve", "--log"])),
            Err(CliError::MissingValue("--log"))
        );
    }

    #[test]
    fn the_help_and_the_version_are_asked_for_explicitly() {
        assert_eq!(parse(&args(&["-h"])), Err(CliError::HelpRequested));
        assert_eq!(
            parse(&args(&["--version"])),
            Err(CliError::VersionRequested)
        );
        assert_eq!(
            parse(&args(&["sync", "--help"])),
            Err(CliError::HelpRequested)
        );
    }

    #[test]
    fn the_ages_parse() {
        assert_eq!(parse_age("30m"), Some(1800));
        assert_eq!(parse_age("2h"), Some(7200));
        assert_eq!(parse_age("7d"), Some(604_800));
        assert_eq!(parse_age("0"), Some(0));
        assert_eq!(parse_age("nonsense"), None);
    }

    #[test]
    fn the_usage_text_names_the_subcommand_rule() {
        let text = usage();
        assert!(text.contains("sync"));
        assert!(text.contains("status"));
        assert!(text.contains("open <id>"));
        assert!(text.contains("FIRST argument"));
    }

    /// C5: the help names the whole accepted surface — the model-install
    /// flags, the consent family, the MCP-hardening flags and every tv verb.
    /// A help that lies about a flag is worse than no help.
    #[test]
    fn the_usage_text_names_the_model_consent_mcp_and_tv_surface() {
        let text = usage();
        for needle in [
            "--digest",
            "--dim",
            "--kind",
            "--tokenizer",
            "--pooling",
            "--pad-id",
            "--max-tokens",
            "--query-prefix",
            "--passage-prefix",
            "--languages",
            "--yes",
            "--allow-network",
            "--allow-share",
            "--address",
            "--peer",
            "--no-rerank",
            "--mcp-max-frame-bytes",
            "--mcp-max-inline-bytes",
            "--mcp-no-adapters",
            "--mcp-redact-secrets",
            "--mcp-no-redact-secrets",
            "--mcp-allow-sensitive-files",
        ] {
            assert!(text.contains(needle), "the help needs `{needle}`");
        }
        for verb in [
            "build", "search", "update", "inspect", "compact", "seal", "hot-tail",
        ] {
            assert!(text.contains(verb), "the help needs the tv verb `{verb}`");
        }
    }

    #[test]
    fn the_flags_default_to_what_they_always_were() {
        let o = Opts::default();
        assert_eq!(o.root, ".");
        assert_eq!(o.limit, 50);
        assert!(!o.json);
        assert_eq!(o.mode, Mode::Auto);
        assert!(!o.gitignore);
        assert_eq!(o.exclude_profile, None);
    }

    #[test]
    fn gitignore_and_exclude_profile_parse_and_validate() {
        let parsed = parse(&args(&["--gitignore", "--exclude-profile", "dev", "query"]))
            .expect("flags parse");
        match parsed {
            Command::Search { query, opts } => {
                assert_eq!(query, "query");
                assert!(opts.gitignore);
                assert_eq!(opts.exclude_profile.as_deref(), Some("dev"));
            }
            other => panic!("unexpected command: {other:?}"),
        }
        assert!(parse(&args(&["--exclude-profile", "bogus", "query"])).is_err());
        assert_eq!(
            parse(&args(&["--exclude-profile"])),
            Err(CliError::MissingValue("--exclude-profile"))
        );

        let cloud = parse(&args(&[
            "--skip-remote-fs",
            "--exclude-profile",
            "all",
            "q",
        ]))
        .expect("cloud flags parse");
        match cloud {
            Command::Search { opts, .. } => {
                assert!(opts.skip_remote_fs);
                assert_eq!(opts.exclude_profile.as_deref(), Some("dev,cloud"));
            }
            other => panic!("unexpected command: {other:?}"),
        }
        match parse(&args(&["--exclude-profile", "cloud", "q"])).expect("cloud profile") {
            Command::Search { opts, .. } => {
                assert_eq!(opts.exclude_profile.as_deref(), Some("cloud"));
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn mcp_flags_and_subcommand_parse_and_validate() {
        use alloc::vec;
        match parse(&args(&["--mcp"])).expect("--mcp parses") {
            Command::Mcp { opts } => {
                assert!(opts.mcp);
                assert!(!opts.mcp_lock_config);
            }
            other => panic!("unexpected command: {other:?}"),
        }
        match parse(&args(&[
            "mcp",
            "--root",
            "/tmp",
            "--mcp-allow-root",
            "/var",
            "--mcp-profile",
            "compact",
            "--mcp-lock-config",
            "--mcp-no-adapters",
            "--mcp-no-redact-secrets",
            "--mcp-allow-sensitive-files",
            "--mcp-max-frame-bytes",
            "131072",
            "--mcp-max-inline-bytes",
            "4096",
            "--mcp-timeout-ms",
            "2500",
            "--mcp-mem-limit",
            "50%",
            "--mcp-audit-log",
            "/tmp/audit.jsonl",
        ]))
        .expect("mcp subcommand parses")
        {
            Command::Mcp { opts } => {
                assert!(opts.mcp);
                assert_eq!(opts.root, "/tmp");
                assert_eq!(opts.mcp_allow_roots, vec![String::from("/var")]);
                assert_eq!(opts.mcp_profile.as_deref(), Some("compact"));
                assert!(opts.mcp_lock_config);
                assert!(opts.mcp_no_adapters);
                assert_eq!(opts.mcp_redact_secrets, Some(false));
                assert!(opts.mcp_allow_sensitive_files);
                assert_eq!(opts.mcp_max_frame_bytes, Some(131072));
                assert_eq!(opts.mcp_max_inline_bytes, Some(4096));
                assert_eq!(opts.mcp_timeout_ms, Some(2500));
                assert_eq!(opts.mcp_mem_limit.as_deref(), Some("50%"));
                assert_eq!(opts.mcp_audit_log.as_deref(), Some("/tmp/audit.jsonl"));
            }
            other => panic!("unexpected command: {other:?}"),
        }
        assert!(parse(&args(&["--mcp", "--mcp-profile", "weird"])).is_err());
        assert_eq!(
            parse(&args(&["--mcp", "--mcp-allow-root"])),
            Err(CliError::MissingValue("--mcp-allow-root"))
        );
        assert!(matches!(
            parse(&args(&["--mcp", "--mcp-timeout-ms", "fast"])),
            Err(CliError::NotANumber("--mcp-timeout-ms", _))
        ));
    }

    #[test]
    fn tv_subcommand_and_tv_dir_flag_parse_correctly() {
        use alloc::vec;
        match parse(&args(&["tv", "build", ".", "--store", "/tmp/s"])).expect("tv build parses") {
            Command::Tv { action, args } => {
                assert_eq!(action, TvAction::Build);
                assert_eq!(
                    args,
                    vec![
                        String::from("."),
                        String::from("--store"),
                        String::from("/tmp/s"),
                    ]
                );
            }
            other => panic!("unexpected command: {other:?}"),
        }
        match parse(&args(&[
            "tv", "search", "foo", "--store", "/tmp/s", "--mmap",
        ]))
        .expect("tv search parses")
        {
            Command::Tv { action, args } => {
                assert_eq!(action, TvAction::Search);
                assert_eq!(args[0], "foo");
                assert!(args.iter().any(|a| a == "--mmap"));
            }
            other => panic!("unexpected command: {other:?}"),
        }
        match parse(&args(&["--tv-dir", "/tmp/s", "grep:foo"])).expect("--tv-dir search parses") {
            Command::Search { query, opts } => {
                assert_eq!(query, "grep:foo");
                assert_eq!(opts.tv_dir.as_deref(), Some("/tmp/s"));
            }
            other => panic!("unexpected command: {other:?}"),
        }
        match parse(&args(&["--root", ".", "tv"])).expect("non-first tv stays search") {
            Command::Search { query, opts } => {
                assert_eq!(query, "tv");
                assert_eq!(opts.root, ".");
            }
            other => panic!("unexpected command: {other:?}"),
        }
        assert_eq!(
            parse(&args(&["--tv-dir"])),
            Err(CliError::MissingValue("--tv-dir"))
        );
        assert_eq!(parse(&args(&["tv"])), Err(CliError::HelpRequested));
        assert!(matches!(
            parse(&args(&["tv", "compact", "--store", "/tmp/s"])).expect("tv compact parses"),
            Command::Tv {
                action: TvAction::Compact,
                ..
            }
        ));
        assert!(matches!(
            parse(&args(&["tv", "seal", "--store", "/tmp/s"])).expect("tv seal parses"),
            Command::Tv {
                action: TvAction::Seal,
                ..
            }
        ));
        assert!(matches!(
            parse(&args(&["tv", "hot-tail", "a.rs", "--store", "/tmp/s"]))
                .expect("tv hot-tail parses"),
            Command::Tv {
                action: TvAction::HotTail,
                ..
            }
        ));
        assert!(parse(&args(&["tv", "bogus"])).is_err());
    }

    #[test]
    fn local_model_install_flags_parse_correctly() {
        let cmd = parse(&args(&[
            "model",
            "install",
            "custom/pt-e5-v1",
            "--file",
            "./model.onnx",
            "--vocab",
            "./tokenizer.json",
            "--base",
            "intfloat/multilingual-e5-small",
            "--dim",
            "384",
            "--digest",
            "deadbeef",
            "--kind",
            "embedder",
            "--tokenizer",
            "unigram",
            "--pooling",
            "mean",
            "--pad-id",
            "0",
            "--max-tokens",
            "512",
            "--query-prefix",
            "query: ",
            "--passage-prefix",
            "passage: ",
            "--languages",
            "pt,en",
            "--yes",
        ]))
        .expect("local model install parses");
        match cmd {
            Command::Model {
                action,
                id,
                grant,
                opts,
            } => {
                assert_eq!(action, ModelAction::Install);
                assert_eq!(id, "custom/pt-e5-v1");
                assert!(grant);
                assert_eq!(opts.file.as_deref(), Some("./model.onnx"));
                assert_eq!(opts.vocab.as_deref(), Some("./tokenizer.json"));
                assert_eq!(
                    opts.base_model.as_deref(),
                    Some("intfloat/multilingual-e5-small")
                );
                assert_eq!(opts.dim, 384);
                assert_eq!(opts.digest.as_deref(), Some("deadbeef"));
                assert_eq!(opts.model_kind.as_deref(), Some("embedder"));
                assert_eq!(opts.tokenizer_kind.as_deref(), Some("unigram"));
                assert_eq!(opts.pooling.as_deref(), Some("mean"));
                assert_eq!(opts.pad_id, Some(0));
                assert_eq!(opts.max_tokens, Some(512));
                assert_eq!(opts.query_prefix.as_deref(), Some("query: "));
                assert_eq!(opts.passage_prefix.as_deref(), Some("passage: "));
                assert_eq!(opts.languages.as_deref(), Some("pt,en"));
            }
            other => panic!("unexpected command: {other:?}"),
        }
        assert!(parse(&args(&["model", "install", "x", "--kind", "other"])).is_err());
        assert_eq!(
            parse(&args(&["model", "install", "x", "--vocab"])),
            Err(CliError::MissingValue("--vocab"))
        );
    }

    #[test]
    fn facts_is_reachable_and_a_flag_typo_names_the_subcommand() {
        // The documented command parses and is reachable: the word is in
        // SUBCOMMANDS, not only in the match behind it.
        match parse(&args(&["facts", "some/dir"])).expect("facts subcommand") {
            Command::Facts { path, .. } => assert_eq!(path, "some/dir"),
            other => panic!("facts parsed as {other:?}"),
        }
        // The hint must not recommend the very spelling just rejected:
        // a subcommand typed as a flag is named as the subcommand.
        let err = alloc::format!(
            "{}",
            CliError::UnknownOption(alloc::string::String::from("--facts"))
        );
        assert!(!err.contains("did you mean '--facts'"), "{err}");
        assert!(err.contains("subcommand"), "{err}");
        // A real typo still gets a flag suggestion.
        let err = alloc::format!(
            "{}",
            CliError::UnknownOption(alloc::string::String::from("--limti"))
        );
        assert!(err.contains("--limit"), "{err}");
    }

    #[test]
    fn rgx_020_cli_commands_and_typo_suggestions_work() {
        use alloc::format;
        match parse(&args(&["formats", "onnx", "--json"])).expect("formats subcommand") {
            Command::Formats { query, opts } => {
                assert_eq!(query.as_deref(), Some("onnx"));
                assert!(opts.json);
            }
            other => panic!("unexpected: {other:?}"),
        }
        match parse(&args(&["--formats", "--json"])).expect("--formats flag") {
            Command::Formats { query, opts } => {
                assert_eq!(query, None);
                assert!(opts.json);
            }
            other => panic!("unexpected: {other:?}"),
        }
        match parse(&args(&["inspect", "a.pdf", "--outline", "--json"])).expect("inspect") {
            Command::Inspect {
                path,
                outline,
                opts,
            } => {
                assert_eq!(path, "a.pdf");
                assert!(outline);
                assert!(opts.json);
            }
            other => panic!("unexpected: {other:?}"),
        }
        match parse(&args(&["--outline", "a.pdf"])).expect("--outline") {
            Command::Outline { path, .. } => assert_eq!(path, "a.pdf"),
            other => panic!("unexpected: {other:?}"),
        }
        match parse(&args(&["extract", "a.zip", "--member", "manifest"])).expect("extract") {
            Command::Extract { path, member, .. } => {
                assert_eq!(path, "a.zip");
                assert_eq!(member.as_deref(), Some("manifest"));
            }
            other => panic!("unexpected: {other:?}"),
        }
        match parse(&args(&["--doctor", "--json"])).expect("--doctor") {
            Command::Doctor { opts } => assert!(opts.json),
            other => panic!("unexpected: {other:?}"),
        }
        match parse(&args(&["--mcp-config", "codex", "--root", "."])).expect("--mcp-config") {
            Command::McpConfig { client, .. } => assert_eq!(client, "codex"),
            other => panic!("unexpected: {other:?}"),
        }
        match parse(&args(&["--root", ".", "inspect"])).expect("non-first inspect stays search") {
            Command::Search { query, .. } => assert_eq!(query, "inspect"),
            other => panic!("unexpected: {other:?}"),
        }

        let err = parse(&args(&["--hybird", "q"])).unwrap_err();
        let msg = format!("{err}");
        assert!(msg.contains("--hybrid"), "expected typo tip in: {msg}");

        match parse(&args(&["-U", "regex:foo\\nbar"])).expect("-U") {
            Command::Search { query, opts } => {
                assert_eq!(query, "regex:foo\\nbar");
                assert!(opts.multiline);
                assert!(!opts.multiline_dotall);
            }
            other => panic!("unexpected: {other:?}"),
        }
        match parse(&args(&["--multiline", "regex:a"])).expect("--multiline") {
            Command::Search { opts, .. } => {
                assert!(opts.multiline);
                assert!(!opts.multiline_dotall);
            }
            other => panic!("unexpected: {other:?}"),
        }
        match parse(&args(&["--multiline-dotall", "regex:a.*b"])).expect("--multiline-dotall") {
            Command::Search { opts, .. } => {
                assert!(opts.multiline);
                assert!(opts.multiline_dotall);
            }
            other => panic!("unexpected: {other:?}"),
        }
    }
}
