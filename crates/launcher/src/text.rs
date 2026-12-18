// SPDX-License-Identifier: Apache-2.0

//! The words the launcher says, and the languages they can be said in.
//!
//! Every sentence a user can read is in this module, and nowhere else:
//! the labels the menu shows, the sentences the launcher refuses with,
//! the line that says the daemon is not there, the window's placeholder.
//! The code is written in English and the **product** is not: the launcher
//! was built with Portuguese labels on purpose, and the words are the
//! product's, so they belong in a table where a second language is a
//! second column and not a patch over a dozen files.
//!
//! The table is built by a macro so the two languages cannot drift: a
//! word that one language has and the other does not is a word that does
//! not compile. The English column is the base — it is the language the
//! code is written in — and Portuguese is the translation.
//!
//! The crate is `no_std` and has no dependencies, so the table is a
//! `&'static str` per language and the language is a byte. Reading the
//! environment is the machine's business and happens in the binary; this
//! module only knows how to turn a code like `pt-BR` into a language.
//!
//! A word that does not fit the sentence around it is a word with a
//! placeholder in it: `no_preview` is `"{} has no preview"`, and the
//! thing that has no preview is put in the hole by the caller.

use alloc::boxed::Box;
use alloc::string::{String, ToString};
use core::sync::atomic::{AtomicBool, AtomicPtr, Ordering};

use crate::bindings::Binding;
pub use crate::lang_table::{ALL_LANGS, LANG_COUNT, LANG_META, Lang, LangMeta};
use crate::lang_table::{lang_from_id, lang_slot};

/// Compiled LZSS + shared-dictionary pack of all non-English/Portuguese UI locales.
static LOCALES_PACK: &[u8] = include_bytes!("locales.rgyi18n");

/// Per-language cache of decoded `'static` [`Text`] tables (`null` until first access).
static TEXT_CACHE: [AtomicPtr<Text>; LANG_COUNT] =
    [const { AtomicPtr::new(core::ptr::null_mut()) }; LANG_COUNT];

/// Lightweight `#![no_std]` spin-lock guarding cold first-time decode so a language
/// is decoded and leaked at most once per process even under concurrent access.
static CACHE_INIT_LOCK: AtomicBool = AtomicBool::new(false);

impl Lang {
    /// Every language the launcher ships (all living languages with >= 10M native speakers
    /// plus every legacy `rgy_core::lang::LangId`).
    pub const ALL: &'static [Lang] = ALL_LANGS;

    /// Stable numeric ID matching `rgy_core::lang::LangId`.
    #[inline]
    pub const fn id(self) -> u16 {
        self as u16
    }

    /// Look up a [`Lang`] from its numeric `rgy_core::lang::LangId`.
    #[inline]
    pub const fn from_id(id: u16) -> Option<Lang> {
        lang_from_id(id)
    }

    /// Metadata row for this language.
    #[inline]
    pub fn meta(self) -> &'static LangMeta {
        &LANG_META[lang_slot(self)]
    }

    /// Canonical lowercase BCP-47 / ISO 639 tag (e.g. `"en"`, `"pt"`, `"zh-hant"`, `"yue"`).
    #[inline]
    pub fn code(self) -> &'static str {
        self.meta().code
    }

    /// Native autonym (e.g. `"Português"`, `"日本語"`, `"العربية"`).
    #[inline]
    pub fn native_name(self) -> &'static str {
        self.meta().native
    }

    /// English language name (e.g. `"Portuguese"`, `"Japanese"`, `"Arabic"`).
    #[inline]
    pub fn english_name(self) -> &'static str {
        self.meta().english
    }

    /// Primary Unicode script name (e.g. `"Latin"`, `"Han"`, `"Devanagari"`, `"Arabic"`).
    #[inline]
    pub fn script(self) -> &'static str {
        self.meta().script
    }

    /// Whether the language is written right-to-left.
    #[inline]
    pub fn is_rtl(self) -> bool {
        self.meta().rtl
    }

    /// Thousands grouping separator for this language.
    #[inline]
    pub fn thousands_sep(self) -> char {
        self.meta().thousands
    }

    /// Optional parent language for graceful string inheritance.
    #[inline]
    pub fn parent(self) -> Option<Lang> {
        self.meta().parent_id.and_then(lang_from_id)
    }

    /// Step to the next (`dir > 0`) or previous (`dir < 0`) shipped language, wrapping around.
    pub fn stepped(self, dir: i32) -> Lang {
        let idx = lang_slot(self) as isize;
        let len = ALL_LANGS.len() as isize;
        let next = (idx + dir as isize).rem_euclid(len) as usize;
        ALL_LANGS[next]
    }

    /// Parse a locale code (BCP-47 / POSIX `LC_ALL` / ISO 639-1 / ISO 639-3).
    ///
    /// Returns `None` when the tag is unrecognized or `"auto"`.
    pub fn try_from_code(code: &str) -> Option<Lang> {
        let raw = code.trim();
        if raw.is_empty()
            || raw.eq_ignore_ascii_case("auto")
            || raw.eq_ignore_ascii_case("c")
            || raw.eq_ignore_ascii_case("posix")
        {
            return None;
        }
        // Strip POSIX encoding (`.UTF-8`) and modifier (`@euro`) suffixes.
        let stripped = raw.split(['.', '@']).next().unwrap_or("");
        let mut norm = String::with_capacity(stripped.len());
        for c in stripped.chars() {
            if c == '_' {
                norm.push('-');
            } else {
                norm.push(c.to_ascii_lowercase());
            }
        }
        let norm = norm.as_str();

        // Pass 1: exact match against canonical code or aliases (handles `zh-tw`, `zh-hant`, `pa-arab`, `pt-br`, etc.).
        for (i, meta) in LANG_META.iter().enumerate() {
            if meta.code == norm || meta.aliases.contains(&norm) {
                return Some(ALL_LANGS[i]);
            }
        }

        // Pass 2: primary language subtag (e.g. `es-mx` -> `es`, `fr-ca` -> `fr`).
        let head = norm.split('-').next().unwrap_or("");
        if !head.is_empty() && head != norm {
            for (i, meta) in LANG_META.iter().enumerate() {
                if meta.code == head || meta.aliases.contains(&head) {
                    return Some(ALL_LANGS[i]);
                }
            }
        }
        None
    }

    /// The language a locale code names, defaulting to [`Lang::English`] for unknown codes.
    pub fn from_code(code: &str) -> Lang {
        Self::try_from_code(code).unwrap_or(Lang::English)
    }

    /// The words in this language.
    pub fn text(self) -> &'static Text {
        Text::for_lang(self)
    }
}

/// Group digits in threes: 5151234 -> "5,151,234".
///
/// The separator is the language's: English groups with a comma, Portuguese
/// with a dot, French and Russian with a space, and so on.
pub fn thousands(n: usize, lang: Lang) -> String {
    grouped(n as u64, lang)
}

/// The digits in threes, whatever the number is.
///
/// The number is a `u64` because the counts are not all the same size: the
/// launcher's counts are a `usize` and a file's size is a `u64` — and a
/// size that did not fit the smaller one would be a wrong fact, which is
/// worse than no fact.
fn grouped(n: u64, lang: Lang) -> String {
    let separator = lang.thousands_sep();
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(separator);
        }
        out.push(c);
    }
    out
}

/// A counted thing, in the number's own number.
///
/// English and Portuguese have two words for a counted thing: one is "1
/// result" and more are "2 results". A vocabulary that knows only the
/// plural says "1 results" — a line that says one thing and means
/// another, and the count is the one thing the user reads.
///
/// The words are the vocabulary's and the rule is here, so the two faces
/// say it the same way. The number is the model's own spelling (grouped
/// in threes), because a count that is written two ways is a count the
/// reader reads twice.
///
/// The number is a `u64` because the counts are not all the same size:
/// the launcher's counts are a `usize` and a file's size is a `u64` — and
/// a size that did not fit the smaller one would be a wrong fact, which
/// is worse than no fact.
pub fn counted(count: u64, lang: Lang, one: &'static str, many: &'static str) -> String {
    let word = if count == 1 { one } else { many };
    word.replace("{}", &grouped(count, lang))
}

/// The count sentence an answer is told with, the same on both faces (X1):
/// a first phase is "still looking", a miss names the question it found
/// nothing for, a whole answer is its count, and an answer cut at the limit
/// says in the same breath that it is not the whole of it. A line that said
/// "50 results" about a list cut at fifty would claim an answer nobody got.
///
/// `complete` is `matches < limit` — the rule `rgy_proto::
/// name_answer_is_complete` writes for every producer of a name answer; the
/// model is `no_std` and asks for no crate, so it holds the same comparison.
pub fn answer_count_sentence(
    matches: u64,
    limit: u64,
    partial: bool,
    question: &str,
    lang: Lang,
) -> String {
    let text = Text::for_lang(lang);
    if partial {
        text.searching.to_string()
    } else if matches == 0 {
        text.no_results_for.replace("{}", question)
    } else if matches < limit {
        counted(matches, lang, text.result, text.results)
    } else {
        counted(matches, lang, text.shown_more_one, text.shown_more)
    }
}

macro_rules! vocabulary {
    ($($field:ident => $english:expr, $portuguese:expr;)*) => {
        /// Every word the launcher says.
        ///
        /// One struct, one field per word: the code asks for the word it
        /// needs by name, and the language is the table it came from.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub struct Text {
            $(
                #[doc = concat!("The English word is `", $english, "`.")]
                pub $field: &'static str,
            )*
        }

        impl Text {
            /// Total number of fields in [`Text`].
            pub const FIELD_COUNT: usize = {
                let mut n = 0usize;
                $(
                    let _ = stringify!($field);
                    n += 1;
                )*
                n
            };

            /// The words in English.
            pub const ENGLISH: Text = Text {
                $($field: $english,)*
            };

            /// The words in Portuguese.
            pub const PORTUGUESE: Text = Text {
                $($field: $portuguese,)*
            };

            /// Build a `'static` [`Text`] from one decoded locale pack block,
            /// inheriting any empty field from `fallback`.
            fn from_decoded(
                decoded: crate::i18n_codec::DecodedLocale,
                fallback: &'static Text,
            ) -> &'static Text {
                let storage: &'static str = Box::leak(decoded.storage.into_boxed_str());
                let spans = decoded.spans;
                let mut idx = 0usize;
                let text = Text {
                    $(
                        $field: {
                            let (s, e) = spans.get(idx).copied().unwrap_or((0, 0));
                            idx += 1;
                            if e > s { &storage[s..e] } else { fallback.$field }
                        },
                    )*
                };
                let _ = idx;
                Box::leak(Box::new(text))
            }

            /// The words in one language.
            ///
            /// English and Portuguese resolve in `O(1)` directly to static `const`
            /// tables. Every other shipped language decompresses its ~3–5 KiB LZSS
            /// block once on first access and caches `&'static Text` lock-free.
            pub fn for_lang(lang: Lang) -> &'static Text {
                match lang {
                    Lang::English => &Text::ENGLISH,
                    Lang::Portuguese => &Text::PORTUGUESE,
                    other => {
                        let slot = lang_slot(other);
                        let cached = TEXT_CACHE[slot].load(Ordering::Acquire);
                        if !cached.is_null() {
                            // SAFETY: `TEXT_CACHE` only ever stores leaked `&'static Text` pointers.
                            return unsafe { &*cached };
                        }
                        let fallback = other.parent().map(Text::for_lang).unwrap_or(&Text::ENGLISH);
                        while CACHE_INIT_LOCK
                            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
                            .is_err()
                        {
                            core::hint::spin_loop();
                        }
                        let cached = TEXT_CACHE[slot].load(Ordering::Acquire);
                        let resolved: &'static Text = if !cached.is_null() {
                            // SAFETY: pointer was published with `Ordering::Release`.
                            unsafe { &*cached }
                        } else if let Some(decoded) =
                            crate::i18n_codec::decode_language(LOCALES_PACK, other.id(), Self::FIELD_COUNT)
                        {
                            let built = Self::from_decoded(decoded, fallback);
                            TEXT_CACHE[slot].store(built as *const Text as *mut Text, Ordering::Release);
                            built
                        } else {
                            TEXT_CACHE[slot].store(fallback as *const Text as *mut Text, Ordering::Release);
                            fallback
                        };
                        CACHE_INIT_LOCK.store(false, Ordering::Release);
                        resolved
                    }
                }
            }
        }
    };
}

vocabulary! {
    // --- the menu's labels -------------------------------------------------
    open => "Open", "Abrir";
    open_folder => "Open folder", "Abrir pasta";
    open_editor => "Open in editor", "Abrir no editor";
    open_terminal => "Open terminal here", "Abrir terminal aqui";
    copy_path => "Copy path", "Copiar caminho";
    copy_name => "Copy name", "Copiar nome";
    copy_folder => "Copy folder path", "Copiar caminho da pasta";
    copy_content => "Copy preview content", "Copiar conteúdo";
    preview => "Preview", "Pré-visualizar";
    action_new_tab => "New tab", "Nova aba";
    action_edit_tab => "Edit tab", "Editar aba";
    action_dup_tab => "Duplicate tab", "Duplicar aba";
    action_reopen_tab => "Reopen closed tab", "Reabrir aba fechada";
    action_pin_tab => "Pin / unpin tab", "Fixar / desafixar aba";
    action_close_tab => "Close tab", "Fechar aba";
    action_close_other_tabs => "Close other tabs", "Fechar outras abas";
    action_move_tab_left => "Move tab left", "Mover aba para a esquerda";
    action_move_tab_right => "Move tab right", "Mover aba para a direita";
    action_tab_accent => "Cycle tab color", "Alternar cor da aba";
    action_save_tab => "Save tab", "Salvar aba";
    action_toggle_mode => "Switch search mode", "Alternar modo de busca";
    action_toggle_split => "Toggle split preview", "Alternar pré-visualização dividida";
    actions => "Actions", "Ações";
    start_daemon => "Start the daemon", "Ligar o daemon";

    // --- the sentence the launcher refuses with -----------------------------
    no_preview => "{} has no preview", "{} não tem pré-visualização";
    // The fallback of a word typed nearly right: the list is not the answer
    // to what the user wrote, and the line under the field is where it says
    // so. A suggestion nobody announced is a search that looks wrong.

    // --- the names of the kinds of thing ------------------------------------
    thing_folder => "a folder", "uma pasta";
    thing_document => "a document", "um documento";
    thing_image => "an image", "uma imagem";
    thing_video => "a video", "um vídeo";
    thing_audio => "an audio file", "um áudio";
    thing_program => "a program", "um programa";
    thing_file => "a file", "um ficheiro";

    // --- the content layer's backend ----------------------------------------
    adapters => "adapters", "adaptadores";
    rgx => "rgx", "rgx";
    no_content => "no content", "sem conteúdo";

    // --- the daemon ----------------------------------------------------------
    no_daemon => "no connection to the daemon", "sem ligação ao daemon";
    // Said instead of `no_daemon` in the window between a first install and
    // the daemon's first index: the launcher has never run in this account
    // and the machine has the service, so the daemon is coming up and its
    // first index is being built. "No connection" would be true and, for
    // minutes, useless — and it is the first thing the user ever reads.
    daemon_first_index => "the daemon is starting; its first index is being built",
        "o daemon está a arrancar; o primeiro índice está a ser construído";
    daemon_slow => "the daemon did not answer in time: {e}", "o daemon não respondeu a tempo: {e}";
    daemon_bad => "the daemon answered badly: {e}", "o daemon respondeu mal: {e}";
    no_daemon_in => "no daemon in {}; {}", "sem daemon em {}; {}";
    // The local fallback: with no daemon at all, the names are searched in an
    // index of the user's own folder, and the line says where and how old.
    // The words that matter come first and the folder last: a long path must
    // not push the state of the index off a line that is cut at the edge.
    local_names_in => "names are searched locally ({}); content search needs the daemon; scope: {}",
        "os nomes são buscados localmente ({}); a busca de conteúdo precisa do daemon; escopo: {}";
    // {} = its age, {} = the entries it holds (the count and its noun are
    // one word: the entries are one entry when there is one). The duration
    // is not here: the window says it once, up front, in the short
    // fragments below.
    local_cached => "index read from disk, {} old, {}",
        "índice lido do disco, com {}, {}";
    // {} = age, {} = the entries.
    local_scanned => "index built, {} old, {}",
        "índice construído, com {}, {}";
    // The short status fragments, near the front of the window's line.
    // {} = how long the build / the cache read took (never the query's time).
    local_built_short => "built in {}", "construído em {}";
    local_read_short => "cache read in {}", "cache lido em {}";
    // What the line says while the first search is not answered yet.
    local_preparing => "Preparing local index…", "Preparando o índice local…";
    local_building => "Building local index…", "Construindo o índice local…";
    // Only said when nothing is working on the index in the background: the
    // launcher that has a background task never promises the first search
    // will do the work.
    local_unread => "not scanned yet: the first search builds it",
        "ainda não varrido: a primeira busca constrói-o";
    // The background task, said inside the same sentence as the snapshot:
    // before it has reached a phase (it is checking for the daemon first),
    // while it looks for the cache, and while it walks the folder.
    local_warm_starting => "index starting in the background",
        "índice a iniciar em segundo plano";
    local_warm_preparing => "preparing the index in the background",
        "a preparar o índice em segundo plano";
    local_warm_building => "building the index in the background",
        "a construir o índice em segundo plano";
    local_scan_failed => "the scan failed: {}", "a varredura falhou: {}";
    tree_not_followed =>"the tree is no longer followed by the daemon",
        "a árvore já não é seguida pelo daemon";
    tree_never_followed => "the daemon does not follow this tree: the index is a snapshot",
        "o daemon não segue esta árvore: o índice é uma fotografia";

    // --- the searches --------------------------------------------------------
    name_search_failed => "the name search failed", "a busca de nomes falhou";
    content_search_failed => "the content search failed", "a busca de conteúdo falhou";
    no_files_to_read => "the name half gave no result; there are no files to read",
        "a parte dos nomes deu nenhum resultado; não há ficheiros para ler";

    // --- the rgx fallback ----------------------------------------------------
    rgx_needs_a_name_scope =>
        "rgx only answers over the scope of a name search, and without the daemon there was no search at all",
        "o rgx só responde sobre o escopo de uma busca de nomes, e sem o daemon não houve nenhuma";
    content_needs_the_daemon =>
        "the content layer needs the daemon (searchd) or rgx on the PATH",
        "a camada de conteúdo precisa do daemon (searchd) ou do rgx no PATH";
    no_time_for_rgx => "there was no time left for rgx", "não sobrou tempo para o rgx";
    scope_late => "the scope became ready too late: the window is {}",
        "o escopo ficou pronto tarde demais: a janela é de {}";
    scope_not_ready_in => "the scope was not ready in {}", "o escopo não ficou pronto em {}";
    scope_not_ready => "the scope was not ready", "o escopo não ficou pronto";
    rgx_no_symbols => "rgx does not answer symbol queries", "o rgx não responde a símbolos";
    rgx_not_runnable => "rgx could not be run: {e}", "o rgx não pôde ser executado: {e}";
    rgx_no_output => "rgx returned nothing", "o rgx não devolveu nada";
    rgx_failed => "rgx failed ({status})", "o rgx falhou ({status})";
    rgx_no_answer => "rgx did not answer in {}", "o rgx não respondeu em {}";
    rgx_ended_silent => "rgx ended without answering", "o rgx terminou sem responder";

    // --- the line under the field --------------------------------------------
    // {} = the question. Said in place of a bare "0 results" when the
    // answer to a question that was asked had nothing in it: the count is
    // the truth, and this is the truth with the question in it.
    no_results_for => "no results for “{}”", "sem resultados para “{}”";
    no_results_tab_hint => "tab “{tab}” filters {filters} · Ctrl+Tab to switch",
        "aba “{tab}” filtra {filters} · Ctrl+Tab para trocar";
    no_starred_files => "no starred files yet · press Ctrl+D on a result to star it",
        "nenhum ficheiro favorito · pressione Ctrl+D num resultado para marcar";
    // The line under an empty field, before anything was asked: what the
    // field takes.
    empty_hint => "type to search · > for commands · F1 for the keys",
        "escreva para procurar · > para comandos · F1 para as teclas";

    // --- the help panel ------------------------------------------------------
    // What each key does, as the help panel spells it. The keys are the
    // same in every language; the words are the table's.
    help_open_close => "opens and closes the window", "abre e fecha a janela";
    help_move => "moves the selection", "move a seleção";
    help_escape => "closes the help, the preview, the menu, then the window",
        "fecha a ajuda, a pré-visualização, o menu, e depois a janela";
    help_delete_word => "deletes the word before the caret",
        "apaga a palavra antes do cursor";
    help_delete_word_forward => "deletes the word after the caret",
        "apaga a palavra depois do cursor";
    help_select_all => "selects all text in the field",
        "seleciona todo o texto no campo";
    help_caret_start => "moves the caret to the start of the field",
        "move o cursor para o início do campo";
    help_caret_end => "moves the caret to the end of the field",
        "move o cursor para o fim do campo";
    help_word_left => "moves the caret to the start of the word before it",
        "move o cursor para o início da palavra anterior";
    help_word_right => "moves the caret to the end of the word after it",
        "move o cursor para o fim da palavra seguinte";
    help_history_older => "the query used before this one",
        "a consulta usada antes desta";
    help_history_newer => "the query used after this one",
        "a consulta usada depois desta";
    help_clear => "empties the field", "esvazia o campo";
    help_cut => "cuts the selected text", "corta o texto selecionado";
    help_undo_redo => "undoes or redoes the last edit", "desfaz ou refaz a última edição";
    help_word_select => "extends the selection by words", "estende a seleção por palavras";
    help_paste => "pastes from the clipboard", "cola da área de transferência";
    help_context => "right-click field: list order · right-click row: actions",
        "clique direito no campo: ordem · na linha: ações";
    help_quick_open => "opens one of the first 9 results", "abre um dos primeiros 9 resultados";
    help_settings => "opens settings", "abre as configurações";
    help_newline => "inserts a new line (input.newline); opens the folder when another key is the newline",
        "insere nova linha (input.newline); abre a pasta quando outra tecla é a de nova linha";
    help_page => "pages the list, or the preview when one is open",
        "pagina a lista, ou a pré-visualização quando aberta";
    help_delete_forward => "deletes the character at the caret", "apaga o caractere no cursor";
    help_mark => "marks the row and moves: batch copy (Ctrl+C) and star (Ctrl+D)",
        "marca a linha e move: cópia (Ctrl+C) e favorito (Ctrl+D) em lote";
    help_quick_tab => "switches to tab 1–9", "muda para a aba 1–9";
    help_reorder_tab => "moves the active tab left / right", "move a aba ativa para a esquerda / direita";
    help_caret => "moves the caret: one character, the start and the end, by words",
        "move o cursor: um carácter, o início e o fim, por palavras";
    help_tab => "finishes a command or a filter word", "completa um comando ou uma palavra de filtro";
    help_history => "the queries you used before, back and forward",
        "as consultas que usou antes, para trás e para a frente";
    help_close => "opens and closes this help", "abre e fecha esta ajuda";
    help_click => "selects the row under the pointer; runs an action in the actions column",
        "seleciona a linha sob o ponteiro; executa uma ação na coluna de ações";
    help_double_click => "opens it", "abre-a";
    help_wheel => "moves the selection three rows a notch; scrolls the preview when one is open",
        "move a seleção três linhas por toque; rola a pré-visualização quando aberta";
    help_zoom => "zoom in / out / reset (or Ctrl+wheel)",
        "aumentar / diminuir / restaurar zoom (ou Ctrl+roda)";
    notice_no_tab => "no tab {n}", "não há aba {n}";
    notice_no_result => "no result {n}", "não há resultado {n}";
    notice_split_narrow => "the split preview needs at least 100 columns",
        "a pré-visualização dividida precisa de ao menos 100 colunas";
    help_paste_unix => "paste is the terminal's own key (often Ctrl+Shift+V)",
        "colar é a tecla do próprio terminal (geralmente Ctrl+Shift+V)";
    // --- `>daemon`: starting the daemon from the launcher ---------------------
    // Said on the line under the field after "no connection to the
    // daemon": the user reads what is wrong and, in the same breath, the
    // way to fix it.
    daemon_hint => ">daemon starts it", ">daemon liga-o";
    daemon_starting => "starting the daemon…", "a iniciar o daemon…";
    daemon_started => "the daemon is starting; the field answers as soon as it is up",
        "o daemon está a iniciar; o campo responde assim que ele estiver de pé";
    daemon_start_refused => "the daemon could not be registered:", "o daemon não pôde ser registado:";
    daemon_tool_missing => "rgy-autostart is not beside the launcher, so the daemon cannot be started from here",
        "o rgy-autostart não está ao lado do launcher, por isso o daemon não pode ser ligado daqui";
    // The launcher writes its own login entry in an account that has none
    // (the package writes it for the account that installed). A failure is
    // a sentence and not a silence: a launcher that does not start at the
    // next login has to say why.
    launcher_entry_refused => "the launcher's login entry could not be written: {}",
        "a entrada de login do launcher não pôde ser escrita: {}";

    help_has_the_keyboard => "the keys are listed here · Esc goes back",
        "as teclas estão listadas aqui · Esc volta";

    // --- the window ----------------------------------------------------------
    placeholder => "Search files, apps or commands…", "Buscar arquivos, apps ou comandos…";
    could_not_open => "{} could not be opened ({})", "{} não pôde ser aberto ({})";
    no_room_for_the_actions => "no room for the actions", "sem espaço para as ações";
    screen_refused_the_surface => "the screen refused the translucent surface",
        "o ecrã recusou a superfície translúcida";

    // --- the name in the header ----------------------------------------------
    //
    // The graphical window's title and the terminal's header are two
    // faces of the same launcher, and two faces that carry two names
    // are a launcher the user has to learn twice: the window says
    // "rgxy", so the terminal says it too, or the two faces disagree
    // about what they are.
    //
    // The other name belongs to the tool that keeps an index in its own
    // process, and that tool says its own.
    brand_launcher => "rgxy", "rgxy";
    brand_index => "zen-rs", "zen-rs";

    // --- the clipboard -------------------------------------------------------
    clipboard_is_busy => "the clipboard is busy", "a área de transferência está ocupada";
    clipboard_is_empty => "the clipboard has no text", "a área de transferência não tem texto";
    clipboard_not_emptied => "the clipboard could not be emptied",
        "a área de transferência não pôde ser esvaziada";
    clipboard_not_reserved => "the clipboard memory could not be reserved",
        "a memória da área de transferência não pôde ser reservada";
    clipboard_not_locked => "the clipboard memory could not be locked",
        "a memória da área de transferência não pôde ser bloqueada";
    path_not_copied => "the path could not go to the clipboard",
        "o caminho não pôde ir para a área de transferência";
    nothing_to_paste => "nothing to paste", "nada para colar";
    path_copied => "path copied", "caminho copiado";
    name_copied => "name copied", "nome copiado";
    folder_copied => "folder path copied", "caminho da pasta copiado";
    content_copied => "content copied", "conteúdo copiado";
    marked_copied => "{count} paths copied", "{count} caminhos copiados";
    tab_saved => "tab saved: {name}", "aba salva: {name}";
    notice_tab_pinned => "pinned tab: {name}", "aba fixada: {name}";
    notice_tab_unpinned => "unpinned tab: {name}", "aba desafixada: {name}";
    notice_tab_reopened => "reopened tab: {name}", "aba reaberta: {name}";
    notice_no_closed_tabs => "no recently closed tab to reopen", "nenhuma aba fechada recente para reabrir";
    notice_tab_pinned_no_close => "tab “{name}” is pinned (unpin before closing)",
        "a aba “{name}” está fixada (desafixe antes de fechar)";
    notice_tab_duplicated => "duplicated tab: {name}", "aba duplicada: {name}";
    notice_tab_updated => "updated tab: {name}", "aba atualizada: {name}";
    editor_failed => "could not launch editor: {e}", "não foi possível abrir o editor: {e}";
    terminal_opened => "terminal opened", "terminal aberto";
    // Ctrl+C over a selection in the field copies the text, and the
    // line says what left rather than calling a query a path.
    text_copied => "selection copied", "seleção copiada";

    // --- the results ---------------------------------------------------------
    no_result => "no result", "nenhum resultado";
    no_result_selected => "no result selected", "nenhum resultado selecionado";

    // --- the history, the settings and the hotkey ---------------------------
    history_not_read => "the history could not be read: {err}", "o histórico não pôde ser lido: {err}";
    history_not_saved => "the history was not saved: {reason}", "o histórico não foi gravado: {reason}";
    settings_not_read => "the settings could not be read: {err}", "as configurações não puderam ser lidas: {err}";
    hotkey_not_installed => "the global shortcut was not installed: {reason}",
        "o atalho global não foi instalado: {reason}";
    history => "history", "histórico";
    queries_not_read => "the query history could not be read: {err}",
        "o histórico de consultas não pôde ser lido: {err}";
    queries_not_saved => "the query history was not saved: {reason}",
        "o histórico de consultas não foi gravado: {reason}";

    // --- the preview ---------------------------------------------------------
    file_not_read => "the file could not be read: {e}", "não foi possível ler o ficheiro: {e}";
    binary_file => "binary file · {}", "ficheiro binário · {}";
    bytes => "{} bytes", "{} bytes";
    byte => "{} byte", "{} byte";
    entries => "{} entries", "{} entradas";
    entry => "{} entry", "{} entrada";
    empty_file => "(empty file)", "(ficheiro vazio)";
    preview_lines_above => "… {} lines above", "… {} linhas acima";

    // --- the notification area -----------------------------------------------
    // The words of the icon the launcher leaves in the notification area:
    // the tip the shell shows when the pointer rests on it, the title of
    // the menu the right button opens, and the menu's items.
    //
    // They are here and not in the Windows crate because the vocabulary is
    // the product's: a word a user reads is a word of the table.
    tray_tip => "rgxy — search files, apps or commands",
        "rgxy — buscar arquivos, apps ou comandos";
    // The menu's first line is the product's name, not a command: it says
    // which program the menu belongs to, the way other programs' menus do,
    // and the platform is told to make it unchooseable. The name is the
    // same in every language.
    tray_title => "rgy", "rgy";
    tray_search => "Search", "Buscar";
    // The panel is opened by `>settings` from the field, and the icon's
    // menu is where a user who has forgotten the command looks for it.
    tray_settings => "Settings", "Configurações";
    // The file is opened in the system's editor, and the item says what
    // the user goes there to do: edit it.
    tray_edit_json => "Edit settings.json", "Editar settings.json";
    tray_quit => "Quit", "Sair";

    // --- the terminal's own words --------------------------------------------
    // The terminal is the launcher without a desktop, so it says the same
    // words in the same language.
    terminal_open => "print the path", "imprime o caminho";
    terminal_open_folder => "the folder that holds it", "a pasta que o contém";
    terminal_copy_path => "the path, to copy", "o caminho, para copiar";
    terminal_preview => "the first lines of the file", "as primeiras linhas do ficheiro";
    terminal_menu => "this list", "esta lista";
    terminal_settings => "the settings, in the file", "as configurações, no ficheiro";
    // The terminal has no machine behind `>daemon`: it says the command
    // that does it, because a user at a terminal can type it.
    notice_daemon => "start the daemon with: rgy-autostart install",
        "inicie o daemon com: rgy-autostart install";
    terminal_settings_file => "the settings live in {}", "as configurações vivem em {}";
    // The legend the terminal shows when no result is selected: the keys
    // the interface answers to, and what each of them does.
    notice_keys => "keys", "teclas";
    notice_quit => "asks whether to leave the session",
        "pergunta se sai da sessão";
    notice_close_panel => "closes the panel, then asks before the session ends",
        "fecha o painel, depois pergunta antes de a sessão terminar";
    // The box that asks before the session ends. It is the terminal's own:
    // the window leaves by its own frame, and the terminal is the face a
    // user leaves only by asking. Both answers name the key that takes
    // them in the line under the question, so a user with no mouse and no
    // exotic keyboard still knows the way out.
    notice_quit_title => "leave rgy?", "sair do rgy?";
    notice_quit_body => "the terminal will go back to the shell",
        "o terminal volta para a shell";
    notice_quit_hint => "← → · y leave · n stay · Esc stays",
        "← → · y sai · n fica · Esc fica";
    quit_leave => "leave", "sair";
    quit_stay => "stay", "ficar";
    // The command palette: the `>` commands, with the `/` that opens the
    // list of them. The hint is the line under the list.
    command_palette_help => "↑ ↓ choose · Tab completes · Enter runs · Esc closes",
        "↑ ↓ escolhe · Tab completa · Enter executa · Esc fecha";
    notice_unknown_command => "unknown command", "comando desconhecido";

    // The terminal's notices: what a command did, and what it could not
    // do. They are the product's words like every other sentence — a
    // terminal that says its chrome in Portuguese and its panels in
    // English is a launcher that speaks two languages at once.
    notice_nothing => "nothing to act on", "nada sobre o que agir";
    notice_folder_title => "folder", "pasta";
    notice_folder => "the terminal cannot open a folder — this is the one that holds it:",
        "o terminal não abre uma pasta — esta é a que a contém:";
    notice_copy_title => "copy", "copiar";
    notice_copy => "the terminal has no clipboard — copy the path from here:",
        "o terminal não tem área de transferência — copie o caminho daqui:";
    notice_preview_title => "preview — {}", "pré-visualização — {}";

    // --- the terminal's actions, really carried out -------------------------
    // The window has a machine behind it and, since the runner seam, so
    // does the terminal. These are the sentences an action says *after* it
    // has done something, and the ones it says when the machine refused.
    // Every one names the path, because a panel that says "done" about a
    // file the user did not choose is a panel the user cannot trust.
    notice_open_title => "opened", "aberto";
    notice_opened => "opened {} with its default program",
        "abriu {} com o programa predefinido";
    notice_open_failed => "could not open {}: {}", "não pôde abrir {}: {}";
    notice_folder_opened => "opened the folder that holds {}",
        "abriu a pasta que contém {}";
    notice_folder_failed => "could not open the folder of {}: {}",
        "não pôde abrir a pasta de {}: {}";
    notice_terminal_title => "open terminal", "abrir terminal";
    notice_terminal_opened => "opened a terminal for {}",
        "abriu um terminal para {}";
    notice_terminal_failed => "could not open a terminal for {}: {}",
        "não pôde abrir um terminal para {}: {}";
    notice_no_terminal => "the terminal cannot open a shell in this mode — folder: {}",
        "o terminal não abre uma consola neste modo — pasta: {}";
    notice_copied => "copied {} to the clipboard",
        "copiou {} para a área de transferência";
    notice_copied_terminal => "wrote {} to the terminal's clipboard",
        "escreveu {} para a área de transferência do terminal";
    notice_copy_failed => "could not copy {} to the clipboard: {}",
        "não pôde copiar {} para a área de transferência: {}";
    notice_paste_title => "paste", "colar";
    notice_paste_empty => "the clipboard has no text — paste with your terminal's shortcut",
        "a área de transferência não tem texto — cole com o atalho do terminal";
    notice_action_menu_title => "actions — {}", "ações — {}";
    notice_panel_help => "↑ ↓ move · Enter runs · Esc closes",
        "↑ ↓ move · Enter executa · Esc fecha";
    notice_settings_help => "← → change · ↑ ↓ move · Esc closes",
        "← → altera · ↑ ↓ move · Esc fecha";
    notice_settings_saved => "the settings were saved",
        "as configurações foram gravadas";
    notice_settings_failed => "the settings were not saved: {}",
        "as configurações não foram gravadas: {}";

    // The box is empty: there is no question yet, and "no matches" is the
    // answer to a question nobody asked.
    terminal_type_to_search => "type to search", "escreva para procurar";

    terminal_prose_search => "type to search · > commands · / palette · F1 keys",
        "escreva para buscar · > comandos · / paleta · F1 teclas";

    // The header's count: how many entries the index holds, and the
    // sentence for a count nobody knows.
    //
    // The second one is not decoration. Zero is a fact — "there is
    // nothing here" — and a source that cannot say how big its index is
    // must not be read as an empty one: a header that says "0" about an
    // index of a thousand entries is a wrong fact, and a wrong fact is
    // worse than a sentence that says the number is not known.
    terminal_files_and_folders => "{} files and folders", "{} ficheiros e pastas";
    terminal_file_and_folder => "{} file or folder", "{} ficheiro ou pasta";
    terminal_count_unknown => "count not known", "contagem desconhecida";

    // --- the window's own words -------------------------------------------------
    // The words the window shows that the model does not say: the line under
    // the field, the layer the answer came from, the panel's waiting line.
    // They are here and not in the binary because the vocabulary is the
    // product's: a word that a user reads is a word of the table, and a
    // table per crate is a table a word can be missing from.
    searching => "searching…", "procurando…";
    results => "{} results", "{} resultados";
    result => "{} result", "{} resultado";
    // The count of an answer that stopped at the limit: the list on the
    // screen is not the whole answer, and a count that said "50 results"
    // about a list cut at fifty would claim to be the whole of it. One
    // shown is still one, so the number keeps its own noun the way every
    // count in the table does.
    shown_more => "{} shown · there are more", "{} mostrados · há mais";
    shown_more_one => "{} shown · there are more", "{} mostrado · há mais";
    // The marks a row and an answer wear, in the vocabulary so the two faces
    // paint one word and a Portuguese reader is not left with unexplained
    // English (X4). `TV` is the pack-store mark's own name, the same in both.
    cloud_tag => "[cloud]", "[nuvem]";
    pack_store_mark => "TV", "TV";
    of_query => "of \"{query}\"", "de \"{query}\"";
    layer_names => "names", "nomes";
    layer_content => "content", "conteúdo";
    reading => "reading…", "a ler…";
    worker_died => "the thread that asks the daemon died",
        "a thread que pergunta ao daemon morreu";
    rgx_ended_badly => "rgx ended badly: {e}", "o rgx terminou mal: {e}";

    // The word for the panel that has the keyboard.
    //
    // The menu is a column of actions on the right of the window, and the
    // key that opens it gives it the keyboard: the arrows move the action
    // and not the result. The line under the field says so, because a key
    // that moves the selection somewhere else and says nothing is a key
    // the user cannot tell from a frozen one.
    menu_has_the_keyboard => "the actions have the keyboard",
        "as ações têm o teclado";
    palette_has_the_keyboard => "↑ ↓ choose · Tab completes · Enter runs · Esc closes",
        "↑ ↓ escolhe · Tab completa · Enter executa · Esc fecha";
    action_stars => "Starred files", "Ficheiros favoritos";
    action_theme => "Theme", "Tema";
    action_ignore => "Ignore in .rgyignore", "Ignorar no .rgyignore";
    notice_ignored => "Added {pattern} to .rgyignore", "Adicionado {pattern} ao .rgyignore";
    notice_ignore_failed => "Could not update .rgyignore: {e}",
        "Não foi possível atualizar .rgyignore: {e}";
    terminal_theme => "choose theme", "escolher tema";
    theme_dark => "dark", "escuro";
    theme_light => "light", "claro";
    theme_picker_title => "Themes", "Temas";
    theme_picker_help => "↑ ↓ preview · Enter applies · Esc cancels",
        "↑ ↓ pré-visualiza · Enter aplica · Esc cancela";
    theme_applied => "theme set to {name}", "tema definido para {name}";
    theme_unknown => "unknown theme: {name}", "tema desconhecido: {name}";
    theme_needs_a_name => "--theme needs a theme name", "--theme precisa de um nome de tema";
    theme_held_by_json => "theme is set in settings.json", "o tema está definido em settings.json";

    // --- the time the answers take ---------------------------------------------
    // The meter's words. The percentiles are the same in every language a
    // person reads, and the cold start is the one that is translated.
    latency_first => "first", "primeiro";
    latency_avg => "avg", "méd";
    latency_p50 => "p50", "p50";
    latency_p90 => "p90", "p90";

    // --- the commands the user types -----------------------------------------
    write_a_command => "write a command: >open, >folder, >copy, >preview, >menu, >settings, >daemon, >terminal, >copy-name, >copy-folder, >stars, >theme, >edit, >copy-content, >save-tab, >new-tab, >edit-tab, >dup-tab, >reopen-tab, >pin-tab, >close-other-tabs, >mode, >split, >ignore, >vision, >adapt",
        "escreva um comando: >open, >folder, >copy, >preview, >menu, >settings, >daemon, >terminal, >copy-name, >copy-folder, >stars, >theme, >edit, >copy-content, >save-tab, >new-tab, >edit-tab, >dup-tab, >reopen-tab, >pin-tab, >close-other-tabs, >mode, >split, >ignore, >vision, >adapt";
    unknown_command => "unknown command: >{name}", "comando desconhecido: >{name}";

    // --- the settings panel --------------------------------------------------
    settings => "Settings", "Configurações";
    settings_theme => "theme", "tema";
    settings_width => "width", "largura";
    settings_rows => "rows", "linhas";
    settings_position => "position", "posição";
    settings_alpha => "translucency", "transparência";
    settings_zoom => "zoom", "zoom";
    // The keys the user bound: one row per action, and the row says which
    // shortcut does it now.
    settings_tabs => "tabs", "abas";
    settings_plus => "the + of the tabs", "o + das abas";
    settings_tab_keep_query => "keep query per tab", "manter busca por aba";
    // The side of the `+`: the values a row shows, in the language the
    // panel speaks. The file's own words stay `left` and `right`.
    plus_left => "left", "esquerda";
    plus_right => "right", "direita";
    settings_tab_label => "tab name", "nome da aba";
    settings_tab_filters => "tab filters", "filtros da aba";
    settings_tab_langs => "tab languages", "idiomas da aba";
    settings_tab_sort => "tab order", "ordem da aba";
    settings_lang_default => "default languages", "idiomas padrão";
    tab_sort_inherit => "global", "global";
    lang_auto => "auto", "automático";
    settings_key_next_tab => "next tab", "próxima aba";
    settings_key_prev_tab => "previous tab", "aba anterior";
    settings_key_new_tab => "new tab", "nova aba";
    settings_key_close_tab => "close tab", "fechar aba";
    settings_key_star => "star", "estrela";
    help_next_tab => "next tab", "próxima aba";
    help_prev_tab => "previous tab", "aba anterior";
    help_new_tab => "new tab", "nova aba";
    help_close_tab => "closes the active tab", "fecha a aba ativa";
    help_star => "stars the selected file, or takes the star away",
        "marca o ficheiro selecionado com estrela, ou tira-a";
    // What the line under the field says when the star key did something:
    // the key changed a thing the user cannot see in the field, so the line
    // names the file and which way it went. {path} is the file's own path.
    notice_starred => "starred: {path}", "com estrela: {path}";
    notice_unstarred => "the star was taken away: {path}", "a estrela foi tirada: {path}";
    settings_key_delete_word => "delete word", "apagar palavra";
    settings_key_delete_word_forward => "delete word after", "apagar palavra depois";
    settings_key_clear => "clear", "limpar";
    settings_key_select_all => "select all", "selecionar tudo";
    settings_key_caret_start => "caret to start", "cursor para o início";
    settings_key_caret_end => "caret to end", "cursor para o fim";
    settings_key_word_left => "word left", "palavra à esquerda";
    settings_key_word_right => "word right", "palavra à direita";
    settings_key_history_older => "history back", "histórico atrás";
    settings_key_history_newer => "history forward", "histórico à frente";
    // The capture: the panel is waiting for the key that will do it.
    settings_key_press => "press a key…", "prime uma tecla…";
    settings_key_not_known => "that key is not one the launcher knows",
        "essa tecla não é uma que o launcher conheça";
    settings_hotkey => "open with", "abrir com";
    settings_hotkey_window => "double-tap window", "janela do duplo-toque";
    settings_tui => "terminal theme", "tema do terminal";
    settings_fzf => "picker theme", "tema do seletor";
    settings_fzf_args => "picker arguments", "argumentos do seletor";
    settings_theme_dark => "auto dark theme", "tema escuro (auto)";
    settings_theme_light => "auto light theme", "tema claro (auto)";
    settings_empty_view => "empty bar view", "tela inicial vazia";
    settings_preview_layout => "preview layout", "layout da pré-visualização";
    theme_auto => "auto", "automático";
    empty_hint_label => "hint", "dicas";
    empty_recent_label => "recent", "recentes";
    empty_stars_label => "stars", "favoritos";
    preview_overlay_label => "overlay", "sobreposto";
    preview_split_label => "split", "dividido";
    // The wheel's fast step: how many lines a `Ctrl`+wheel notch moves.
    settings_scroll_fast => "fast scroll", "scroll rápido";
    settings_esc_clear => "Esc clears query first", "Esc limpa a busca primeiro";
    settings_newline_key => "multiline key", "tecla multilinha";
    newline_shift_enter => "Shift+Enter", "Shift+Enter";
    newline_ctrl_enter => "Ctrl+Enter", "Ctrl+Enter";
    newline_alt_enter => "Alt+Enter", "Alt+Enter";
    newline_enter => "Enter (Ctrl+Enter opens)", "Enter (Ctrl+Enter abre)";
    settings_symlinks => "symlinks", "symlinks";
    symlinks_show => "show all", "mostrar todos";
    symlinks_dedup => "hide duplicates", "ocultar duplicados";
    symlinks_hide => "hide all", "ocultar todos";
    settings_cloud => "cloud files", "arquivos na nuvem";
    cloud_show => "show all", "mostrar todos";
    cloud_hide => "hide cloud", "ocultar nuvem";
    cloud_only => "cloud only", "apenas nuvem";
    settings_defaults => "restore defaults", "restaurar padrões";
    settings_defaults_confirm => "press Enter or → again to restore defaults",
        "pressione Enter ou → novamente para restaurar os padrões";
    settings_open_json => "open settings.json", "abrir settings.json";
    settings_open_json_hint => "Ctrl+E", "Ctrl+E";
    settings_json_opened => "opened {path}", "aberto {path}";
    settings_latency_display => "timing display", "exibição de tempo";
    latency_display_full => "graph + stats", "gráfico + estatísticas";
    latency_display_average => "last + average", "iteração + média";
    latency_display_last => "last only", "somente iteração";
    latency_display_stats => "stats only", "estatísticas (sem gráfico)";
    latency_display_off => "hidden", "oculto";
    settings_spark_style => "timing graph style", "estilo do gráfico";
    spark_style_bars => "vector bars", "barras vetoriais";
    spark_style_blocks => "unicode blocks", "blocos unicode";
    settings_corners => "window corners", "cantos da janela";
    corners_rounded => "rounded", "arredondados";
    corners_sharp => "sharp", "retos";
    settings_hover => "mouse hover highlight", "destaque ao passar mouse";
    settings_resize_hud => "resize edge guide", "guia ao redimensionar";
    resize_held_by_json => "width is locked in settings.json", "largura travada em settings.json";
    resize_reset_width => "width reset to default", "largura restaurada para o padrão";
    zoom_status => "zoom {pct}%", "zoom {pct}%";
    zoom_reset => "zoom reset to 100%", "zoom restaurado para 100%";
    zoom_held_by_json => "overlay.zoom is locked in settings.json", "overlay.zoom está travado no settings.json";
    // The advanced mode: the row that turns it on, the row it makes room
    // for, and the two values the row shows. The action the second row
    // carries is the binary's; these are the words on the rows.
    settings_advanced => "advanced", "avançado";
    settings_stop_daemon => "stop the daemon and close every searchd",
        "parar o daemon e fechar todos os searchd";
    // The index's two advanced rows: a value that measures the index the
    // launcher's names are searched in, and an action that deletes it so the
    // next search rebuilds. The value's line comes from the binary's reader;
    // these are the words on the rows.
    settings_index_info => "index", "índice";
    settings_index_delete => "delete the index and rebuild", "apagar o índice e reconstruir";
    settings_index_delete_confirm => "press Enter or → again to delete",
        "pressione Enter ou → novamente para apagar";
    settings_index_deleting => "deleting index…", "apagando o índice…";
    // The row beside them that rebuilds the index **now**, and what it
    // answers with. The rebuild is a count of the entries it wrote, in the
    // count's own words; a rebuild that could not run says why. The
    // terminal face owns no index of its own, so its row refuses with a
    // sentence of the same shape as the deletion's.
    settings_index_sync => "sync the index now", "sincronizar o índice agora";
    index_synced => "index rebuilt: {}", "índice reconstruído: {}";
    index_sync_failed => "the index could not be rebuilt: {}",
        "o índice não pôde ser reconstruído: {}";
    index_sync_none => "there is no index to rebuild", "não há índice para reconstruir";
    index_sync_refused => "the terminal cannot rebuild an index it does not own",
        "o terminal não pode reconstruir um índice que não possui";
    // The bundle's two advanced rows, and what each answers with. The path
    // of the bundle is fixed and the export names it whole, because the
    // panel has no field to type a path into and a file nobody can find is
    // a file that was not exported. The import says it **replaced** both
    // parts: an import that merged would be an import that can never take a
    // star away, and the user has to know which of the two it is.
    settings_export => "export settings and stars", "exportar configurações e estrelas";
    settings_import => "import settings and stars", "importar configurações e estrelas";
    settings_import_confirm => "press Enter or → again to replace settings and stars",
        "pressione Enter ou → novamente para substituir configurações e estrelas";
    settings_exported => "settings and {} exported to {path}",
        "configurações e {} exportadas para {path}";
    settings_imported => "imported: the settings and the {} from {path} replaced what was here",
        "importado: as configurações e as {} de {path} substituíram o que aqui estava";
    // A bundle that does not parse changes nothing, and the sentence says
    // both halves: what was wrong, and that the machine is as it was.
    settings_import_refused => "nothing was imported, and nothing was changed: {reason}",
        "nada foi importado, e nada foi alterado: {reason}";
    // The counted noun the two sentences above carry: one star and two
    // stars are two words, the way a count is.
    star_one => "1 star", "1 estrela";
    star_many => "{} stars", "{} estrelas";
    // What the value row says when there is no index at all — never an empty
    // line, which is a row that measured nothing and a user who cannot tell
    // "no index" from "the reader failed".
    index_none => "there is no index", "não há índice";
    // What the deletion answers with. One file and several have two words,
    // the way a count does: "1 file removed" and "3 files removed". Nothing
    // was removed is its own sentence, because it is the case of a user who
    // pressed the row and found there was nothing to press it on.
    index_deleted => "deleted: {}",
        "apagado: {}";
    index_deleted_nothing => "nothing to delete: the index was already gone",
        "nada para apagar: o índice já lá não estava";
    index_delete_failed => "the index was not deleted: {}",
        "o índice não foi apagado: {}";
    index_file_one => "{} file", "{} ficheiro";
    index_files_many => "{} files", "{} ficheiros";
    // The stop with the administrator's rights: the row runs the tool, and
    // only a refusal is asked again as the administrator. The elevated
    // child has no pipe of ours, so the note is about the **effect** and
    // never about what the child printed.
    elevation_refused => "the elevation was refused, so nothing was stopped:",
        "a elevação foi recusada, por isso nada foi parado:";
    elevation_run_by_hand => "as administrator, run:",
        "como administrador, execute:";
    elevation_everything_free => "the service is stopped and no searchd of this installation is running",
        "o serviço está parado e nenhum searchd desta instalação está a correr";
    elevation_service_free_only => "the service is stopped, but a searchd is still running:",
        "o serviço está parado, mas um searchd ainda corre:";
    elevation_images_free_only => "every searchd of this installation is gone, but the service is not stopped",
        "todos os searchd desta instalação desapareceram, mas o serviço não está parado";
    elevation_neither_free => "nothing was freed: the service is not stopped and a searchd is still running:",
        "nada foi libertado: o serviço não está parado e um searchd ainda corre:";
    elevation_service_not_free => "the service is not stopped",
        "o serviço não está parado";
    elevation_no_image_left => "no searchd is left",
        "não sobra nenhum searchd";
    elevation_still_running => "still running:",
        "ainda a correr:";
    state_on => "on", "ligado";
    state_off => "off", "desligado";
    settings_not_saved => "the settings were not saved: {reason}",
        "as configurações não foram gravadas: {reason}";
    hotkey_not_armed => "the hotkey could not be armed: {reason}",
        "o atalho não pôde ser ativado: {reason}";
    // The Wayland session's hotkey goes through the portal, and a portal
    // that is not there is a dead hotkey the user must be told about —
    // with the way out in the same breath: the compositor's own binding.
    wayland_no_gdbus => "the Wayland hotkey portal needs gdbus, which is not installed; bind a key to `rgxy --toggle` in your compositor",
        "o portal de atalhos do Wayland precisa do gdbus, que não está instalado; associe uma tecla a `rgxy --toggle` no seu compositor";
    wayland_no_portal => "this Wayland session has no GlobalShortcuts portal; bind a key to `rgxy --toggle` in your compositor",
        "esta sessão Wayland não tem o portal GlobalShortcuts; associe uma tecla a `rgxy --toggle` no seu compositor";
    wayland_bind_refused => "the Wayland portal refused the hotkey; bind a key to `rgxy --toggle` in your compositor",
        "o portal Wayland recusou o atalho; associe uma tecla a `rgxy --toggle` no seu compositor";
    wayland_portal_lost => "the Wayland portal stopped answering, so the hotkey is off; bind a key to `rgxy --toggle` in your compositor",
        "o portal Wayland deixou de responder, por isso o atalho está desligado; associe uma tecla a `rgxy --toggle` no seu compositor";
    // A colour override is the user's word and is kept, but a theme the
    // gate cannot read is a fact about the machine; the reason is the way
    // back. The frame is the user's language; the ratio detail is the
    // gate's own sentence.
    theme_override_hard_to_read => "colour overrides are hard to read: {reason}",
        "as cores personalizadas são difíceis de ler: {reason}";
    settings_held => "{key} is set in settings.json: edit it there",
        "{key} está definido em settings.json: edite lá";
    settings_defaults_held => "defaults restored, except the keys set in settings.json",
        "padrões restaurados, exceto as chaves definidas em settings.json";

    // --- the dialog that creates a tab --------------------------------------
    new_tab_name => "name", "nome";
    new_tab_filters => "filters", "filtros";
    new_tab_langs => "languages", "idiomas";
    new_tab_hint => "Up/Down choose a filter · Enter takes it · Tab switches field · Esc cancels",
        "Cima/Baixo escolhe um filtro · Enter aceita · Tab muda de campo · Esc cancela";
    edit_tab_hint => "Enter saves tab · Tab switches field · Esc cancels",
        "Enter salva a aba · Tab muda de campo · Esc cancela";
    new_tab_full => "the strip is full: {count} tabs is the most it shows",
        "a barra está cheia: {count} abas é o máximo que ela mostra";

    // --- the context menu: the order of the list ----------------------------
    context_list_order => "list order", "ordem da lista";
    context_order_score => "best match", "melhor resultado";
    context_order_name => "name (A–Z)", "nome (A–Z)";
    context_order_modified => "modified (newest first)",
        "modificado (mais recente primeiro)";
    context_order_index => "index order", "ordem do índice";
    context_mark => "✓", "✓";

    // --- the command line ----------------------------------------------------
    pick_needs_a_query => "--pick needs --query: a picker filters the results of a search",
        "--pick precisa de --query: um picker filtra os resultados de uma busca";
    daemon_address_unknown =>
        "the daemon's address is unknown: neither XDG_CACHE_HOME nor HOME is set",
        "não se sabe onde o daemon escuta: nem XDG_CACHE_HOME nem HOME estão definidos";
    fzf_binary_needs_a_path => "--fzf-binary needs a path", "--fzf-binary precisa de um caminho";
    fzf_arg_needs_an_argument => "--fzf-arg needs an argument", "--fzf-arg precisa de um argumento";
    query_needs_text => "--query needs some text", "--query precisa de um texto";
    limit_needs_a_number => "--limit needs a number", "--limit precisa de um número";
    limit_is_not_a_number => "--limit needs a number: {value}", "--limit precisa de um número: {value}";
    endpoint_needs_an_address => "--endpoint needs an address", "--endpoint precisa de um endereço";
    unknown_option => "unknown option `{other}`", "opção desconhecida `{other}`";
    unknown_endpoint => "unknown endpoint: {text} (use pipe:<name>, uds:<path> or stdio)",
        "endpoint desconhecido: {text} (use pipe:<nome>, uds:<caminho> ou stdio)";
    the_write_failed => "the write failed: {err}", "a escrita falhou: {err}";
    a_picker_needs_a_terminal => "a picker needs a terminal", "um picker precisa de um terminal";
    the_results_did_not_arrive => "the results did not reach the picker: {e}",
        "os resultados não chegaram ao picker: {e}";
    no_graphical_screen => "no graphical screen; the terminal interface is the alternative",
        "sem ecrã gráfico; a interface de terminal é a alternativa";
    no_window_backend =>
        "the floating window has a backend on Windows, Linux and FreeBSD; the terminal interface is the alternative here",
        "a janela flutuante tem backend no Windows, no Linux e no FreeBSD; a interface de terminal é a alternativa aqui";

    // --- the second window ---------------------------------------------------
    //
    // The window is one per session; the terminal is not. A second start
    // that asks for the window instead of taking the claim says which
    // reason it is leaving, and where the launcher that is there went —
    // asked to come to the front, or not found to ask. Two sentences per
    // reason, because "it is up front now" and "I could not find it" are
    // different facts, and a line that said the same thing for both would
    // be wrong for one of them.
    window_already_running => "rgxy: the launcher is already running; it was asked to come to the front",
        "rgxy: o launcher já está a correr; pedi-lhe para vir para a frente";
    window_already_running_unreachable =>
        "rgxy: the launcher is already running, and it did not answer; use its hotkey or its icon",
        "rgxy: o launcher já está a correr e não respondeu; use o atalho ou o ícone";

    // --- counted index entries & language selector ---------------------------
    entry_one => "1 entry", "1 entrada";
    entry_many => "{} entries", "{} entradas";
    age_ago => "ago", "atrás";
    settings_language => "language", "idioma";
    settings_language_auto => "auto (system)", "auto (sistema)";
    language_status => "language: {}", "idioma: {}";
    language_held_by_json => "language is locked in settings.json", "idioma travado em settings.json";

    // --- settings UX, backdrop adaptation & colorblind accessibility ----------
    action_vision => "colorblind & my colors", "daltonismo e minhas cores";
    action_adapt_backdrop => "adapt theme to backdrop", "adaptar tema ao fundo";
    terminal_vision => "pick high-visibility colors", "escolher cores visíveis";
    terminal_adapt_backdrop => "adapt theme to backdrop", "adaptar tema ao fundo";
    settings_tab_all => "All", "Tudo";
    settings_tab_general => "General", "Geral";
    settings_tab_appearance => "Appearance", "Aparência";
    settings_tab_search => "Search & Tabs", "Busca & Abas";
    settings_tab_shortcuts => "Shortcuts", "Atalhos";
    settings_tab_advanced => "Advanced", "Avançado";
    settings_filter_hint => "/ filter · Tab category · Backspace reset · Esc close",
        "/ filtrar · Tab categoria · Backspace resetar · Esc fechar";
    settings_reset_done => "reset {name} to default", "{name} restaurado ao padrão";
    settings_no_matches => "no settings match \"{query}\"", "nenhuma opção para \"{query}\"";
    settings_adaptive_backdrop => "backdrop adaptation", "tema adaptativo";
    settings_adaptive_strategy => "backdrop strategy", "estratégia adaptativa";
    adaptive_off => "off", "desligado";
    adaptive_suggest => "suggest", "sugerir";
    adaptive_auto => "auto", "automático";
    adaptive_harmony => "harmony", "harmonia";
    adaptive_contrast => "contrast", "contraste";
    backdrop_sampled_suggest => "Backdrop {kind}: Enter to try {theme}",
        "Fundo {kind}: Enter para usar {theme}";
    backdrop_sampled_auto => "Adaptive theme active ({kind}, alpha {alpha})",
        "Tema adaptativo ativo ({kind}, opacidade {alpha})";
    backdrop_kind_dark => "dark", "escuro";
    backdrop_kind_light => "light", "claro";
    backdrop_unavailable => "backdrop capture unavailable in this session",
        "captura de fundo indisponível nesta sessão";
    backdrop_applied => "applied {theme} from backdrop", "aplicado {theme} a partir do fundo";
    notice_adapt_terminal => "backdrop sampling requires the desktop window (rgxy)",
        "a leitura de fundo precisa da janela gráfica (rgxy)";
    settings_vision_profile => "color vision mode", "modo de visão / daltonismo";
    settings_vision_surface => "accessible background", "fundo acessível";
    settings_vision_accent => "my primary color", "minha cor principal";
    settings_vision_match => "my match color", "minha cor de destaque";
    settings_vision_aaa => "ultra contrast (AAA 7:1)", "alto contraste (AAA 7:1)";
    settings_vision_cues => "non-color cues (underline)", "pistas sem cor (sublinhado)";
    vision_profile_off => "off", "desligado";
    vision_profile_protanopia => "protanopia (red-weak)", "protanopia (vermelho fraco)";
    vision_profile_deuteranopia => "deuteranopia (green-weak)", "deuteranopia (verde fraco)";
    vision_profile_tritanopia => "tritanopia (blue-yellow)", "tritanopia (azul-amarelo)";
    vision_profile_achromatopsia => "monochrome high-contrast", "monocromático alto contraste";
    vision_profile_custom => "custom (my colors)", "minhas cores (personalizado)";
    vision_surface_deep_dark => "deep dark", "escuro profundo";
    vision_surface_slate => "slate", "ardósia";
    vision_surface_soft_light => "soft light", "claro suave";
    vision_surface_high_contrast => "high contrast", "alto contraste";
    vision_color_auto => "auto (profile default)", "automático (do perfil)";
    vision_picker_title => "Pick a color you see best ({role})",
        "Escolha a cor que enxerga melhor ({role})";
    vision_saved => "saved accessible palette ({color})",
        "paleta acessível salva ({color})";
    language_picker_hint => "Type language name or code · Enter applies · Esc cancels",
        "Digite idioma ou código · Enter aplica · Esc cancela";
    desc_theme => "Color palette for the window; Enter opens searchable picker",
        "Paleta de cores da janela; Enter abre seletor com busca";
    desc_width => "Window width in logical units (400-1000)",
        "Largura da janela em unidades lógicas (400-1000)";
    desc_rows => "Maximum visible result rows (1-30)",
        "Máximo de linhas visíveis na lista (1-30)";
    desc_across => "Horizontal screen anchor (0% left - 100% right)",
        "Posição horizontal na tela (0% esquerda - 100% direita)";
    desc_down => "Vertical screen anchor (0% top - 100% bottom)",
        "Posição vertical na tela (0% topo - 100% base)";
    desc_alpha => "Window opacity (64 translucent - 255 solid)",
        "Opacidade da janela (64 translúcido - 255 sólido)";
    desc_zoom => "UI zoom percentage (50%-200%); Ctrl++/Ctrl+-/Ctrl+0 also work",
        "Zoom da interface (50%-200%); Ctrl++/Ctrl+-/Ctrl+0 também funcionam";
    desc_hotkey => "Global shortcut that toggles the launcher window",
        "Atalho global que abre ou fecha a janela";
    desc_hotkey_window => "Max milliseconds between double-tap presses (100-1500 ms)",
        "Intervalo máximo entre dois toques (100-1500 ms)";
    desc_language => "UI language across 126 languages; Enter opens searchable list",
        "Idioma da interface (126 idiomas); Enter abre lista com busca";
    desc_adaptive_backdrop => "Sample colors behind the bar on open (suggest or auto-adapt)",
        "Detecta as cores atrás da barra ao abrir (sugerir ou automático)";
    desc_adaptive_strategy => "Harmony matches backdrop polarity; Contrast chooses the opposite",
        "Harmonia acompanha o fundo; Contraste usa a polaridade oposta";
    desc_vision_profile => "Colorblind preset or Custom colors verified for separation",
        "Perfil de daltonismo ou Minhas Cores com contraste verificado";
    desc_vision_surface => "Base surface brightness used in Custom accessible mode",
        "Superfície base usada no modo Minhas Cores";
    desc_vision_accent => "Your clearest color for selection & prompt; Enter opens swatches",
        "Sua cor mais visível para seleção e prompt; Enter abre amostras";
    desc_vision_match => "Your clearest color for matched text; Enter opens swatches",
        "Sua cor mais visível para destaques da busca; Enter abre amostras";
    desc_vision_aaa => "Raise text contrast floor to WCAG AAA (7:1)",
        "Eleva o contraste do texto para WCAG AAA (7:1)";
    desc_vision_cues => "Draw underlines under matches so cues never rely on color alone",
        "Sublinha os termos encontrados para não depender apenas de cor";
    desc_general => "Use ←/→, Enter, or Backspace to reset to default",
        "Use ←/→, Enter ou Backspace para restaurar o padrão";
}

/// Which program is showing the interface.
///
/// The launcher has two faces — the floating window and the terminal —
/// and the window's title carries the launcher's name, so the terminal's
/// header carries it too. The tool that keeps an index in its own
/// process is a different program, and it says its own name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Brand {
    /// The launcher: the window, and the terminal that stands in for it
    /// where there is no desktop.
    Launcher,
    /// The tool that owns an index in its own process.
    Index,
}

impl Brand {
    /// The name, in the language of the table.
    ///
    /// The two names are the same in every language — they are the names
    /// of programs, not sentences — but they come from the table anyway,
    /// because a word a user reads is a word of the table.
    pub fn word(self, text: &Text) -> &'static str {
        match self {
            Brand::Launcher => text.brand_launcher,
            Brand::Index => text.brand_index,
        }
    }
}

/// Fill the holes of a sentence, in order.
///
/// The vocabulary's positional holes are `{}`, and the caller says what
/// goes into them: the first hole takes the first thing, the second the
/// second. A hole with a name in it — `{query}` — belongs to the caller
/// that owns the name, and is filled where it is read.
pub fn fill(sentence: &str, holes: &[&str]) -> String {
    let mut out = sentence.to_string();
    for hole in holes {
        out = out.replacen("{}", hole, 1);
    }
    out
}

impl Text {
    /// The words in English — the base, and what the launcher speaks when
    /// nothing says otherwise.
    pub fn english() -> &'static Text {
        &Text::ENGLISH
    }

    /// The words in Portuguese.
    pub fn portuguese() -> &'static Text {
        &Text::PORTUGUESE
    }
}

/// The words in the language the launcher is speaking.
///
/// The launcher is a client and the window is a machine, so the words are
/// the machine's: the binary reads the environment once and hands the
/// language down, and everything below asks for the word it needs.
pub fn text(lang: Lang) -> &'static Text {
    lang.text()
}

/// The sentence the launcher says when the daemon is not there.
///
/// It is a function and not a constant because it is a word in the
/// vocabulary, and the vocabulary is per language.
pub fn no_daemon(lang: Lang) -> &'static str {
    Text::for_lang(lang).no_daemon
}

/// The sentence a binding's row says, in the language the user reads.
///
/// The window's help and the terminal's legend are the same map: a key the
/// user bound says what it does, and the word is in one place.
pub fn help_word(binding: Binding, lang: Lang) -> &'static str {
    let words = Text::for_lang(lang);
    match binding {
        Binding::DeleteWord => words.help_delete_word,
        Binding::DeleteWordForward => words.help_delete_word_forward,
        Binding::Clear => words.help_clear,
        Binding::SelectAll => words.help_select_all,
        Binding::CaretStart => words.help_caret_start,
        Binding::CaretEnd => words.help_caret_end,
        Binding::WordLeft => words.help_word_left,
        Binding::WordRight => words.help_word_right,
        Binding::HistoryOlder => words.help_history_older,
        Binding::HistoryNewer => words.help_history_newer,
        Binding::NextTab => words.help_next_tab,
        Binding::PrevTab => words.help_prev_tab,
        Binding::NewTab => words.help_new_tab,
        Binding::CloseTab => words.help_close_tab,
        Binding::Star => words.help_star,
    }
}

/// The name of a kind of thing, in the user's language.
///
/// It is what the refusal names: the user does not have to guess which
/// thing the launcher refused.
pub fn thing_of(kind: crate::results::IconKind, lang: Lang) -> &'static str {
    let text = Text::for_lang(lang);
    match kind {
        crate::results::IconKind::Folder => text.thing_folder,
        crate::results::IconKind::Document => text.thing_document,
        crate::results::IconKind::Image => text.thing_image,
        crate::results::IconKind::Video => text.thing_video,
        crate::results::IconKind::Audio => text.thing_audio,
        crate::results::IconKind::Application => text.thing_program,
        crate::results::IconKind::File => text.thing_file,
    }
}

/// The sentence the launcher refuses with, in the user's language.
pub fn no_preview_of(kind: crate::results::IconKind, lang: Lang) -> String {
    Text::for_lang(lang)
        .no_preview
        .replace("{}", thing_of(kind, lang))
}

/// Message shown instead of file contents when a preview target is a
/// cloud-only placeholder (so opening/reading it will not trigger a download).
pub fn cloud_placeholder_preview(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => {
            "arquivo na nuvem (placeholder) — armazenado apenas online (abra o arquivo para baixar)"
        }
        _ => "cloud placeholder — stored online only (open file to download and view)",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;

    #[test]
    fn english_is_the_base() {
        assert_eq!(Text::for_lang(Lang::English), &Text::ENGLISH);
        assert_eq!(Text::english().open, "Open");
    }

    /// X1: one count sentence for both faces — a miss names the question, a
    /// whole answer is its count, a capped one says there is more, a first
    /// phase is still looking.
    #[test]
    fn the_count_sentence_is_the_same_rule_on_both_faces() {
        let en = Lang::English;
        // A miss names the question it found nothing for.
        assert_eq!(
            answer_count_sentence(0, 50, false, "zebra", en),
            "no results for “zebra”"
        );
        // A whole answer is its count.
        assert_eq!(answer_count_sentence(3, 50, false, "q", en), "3 results");
        assert_eq!(answer_count_sentence(1, 50, false, "q", en), "1 result");
        // An answer cut at the limit says there is more, not "50 results".
        assert_eq!(
            answer_count_sentence(50, 50, false, "q", en),
            "50 shown · there are more"
        );
        // A first phase is still looking, never a count.
        assert_eq!(
            answer_count_sentence(12, 50, true, "q", en),
            Text::english().searching
        );
    }

    #[test]
    fn the_code_names_the_language() {
        assert_eq!(Lang::from_code("en"), Lang::English);
        assert_eq!(Lang::from_code("en-US"), Lang::English);
        assert_eq!(Lang::from_code("pt"), Lang::Portuguese);
        assert_eq!(Lang::from_code("pt-BR"), Lang::Portuguese);
        assert_eq!(Lang::from_code("pt_PT"), Lang::Portuguese);
        assert_eq!(Lang::from_code("PT-br"), Lang::Portuguese);
    }

    #[test]
    fn a_language_the_launcher_does_not_ship_is_english() {
        assert_eq!(Lang::from_code("de-DE"), Lang::German);
        assert_eq!(Lang::from_code("zz-ZZ"), Lang::English);
        assert_eq!(Lang::from_code(""), Lang::English);
        assert_eq!(Lang::from_code("klingon"), Lang::English);
    }

    #[test]
    fn both_languages_have_a_word_for_every_field() {
        // The macro makes a missing field a compile error; this makes an
        // empty one a test failure, because a word that is empty is a
        // blank label on the screen.
        for lang in Lang::ALL {
            let text = Text::for_lang(*lang);
            assert!(!text.open.is_empty(), "{lang:?}");
            assert!(!text.open_folder.is_empty(), "{lang:?}");
            assert!(!text.copy_path.is_empty(), "{lang:?}");
            assert!(!text.preview.is_empty(), "{lang:?}");
            assert!(!text.actions.is_empty(), "{lang:?}");
            assert!(!text.no_preview.is_empty(), "{lang:?}");
            assert!(!text.thing_folder.is_empty(), "{lang:?}");
            assert!(!text.placeholder.is_empty(), "{lang:?}");
            assert!(!text.no_daemon.is_empty(), "{lang:?}");
            assert!(!text.menu_has_the_keyboard.is_empty(), "{lang:?}");
            assert!(!text.terminal_files_and_folders.is_empty(), "{lang:?}");
            assert!(!text.terminal_file_and_folder.is_empty(), "{lang:?}");
            assert!(!text.terminal_count_unknown.is_empty(), "{lang:?}");
            assert!(!text.brand_launcher.is_empty(), "{lang:?}");
            assert!(!text.brand_index.is_empty(), "{lang:?}");
            // The counted things, both numbers: a word that is empty in one
            // language is a line with a hole in it.
            assert!(!text.result.is_empty(), "{lang:?}");
            assert!(!text.results.is_empty(), "{lang:?}");
            assert!(!text.entry.is_empty(), "{lang:?}");
            assert!(!text.entries.is_empty(), "{lang:?}");
            assert!(!text.byte.is_empty(), "{lang:?}");
            assert!(!text.bytes.is_empty(), "{lang:?}");
        }
    }

    #[test]
    fn the_refusal_names_the_thing_in_the_language() {
        let reason = no_preview_of(crate::results::IconKind::Folder, Lang::English);
        assert!(reason.contains("a folder"), "{reason}");
        assert!(reason.contains("no preview"), "{reason}");

        let reason = no_preview_of(crate::results::IconKind::Folder, Lang::Portuguese);
        assert!(reason.contains("uma pasta"), "{reason}");
        assert!(reason.contains("pré-visualização"), "{reason}");
    }

    #[test]
    fn every_language_ships_and_english_is_one_of_them() {
        assert_eq!(Lang::ALL.len(), LANG_COUNT);
        assert!(
            Lang::ALL.len() >= 100,
            "ships all >=10M native speaker languages"
        );
        assert!(Lang::ALL.contains(&Lang::English));
        assert!(Lang::ALL.contains(&Lang::Portuguese));
        assert_eq!(Lang::from_code("es-MX"), Lang::Spanish);
        assert_eq!(Lang::from_code("zh-TW"), Lang::ChineseTraditional);
        assert_eq!(Lang::from_code("yue"), Lang::Cantonese);
        assert_eq!(Lang::from_code("ja_JP.UTF-8"), Lang::Japanese);
        assert_eq!(Lang::from_code("ar_EG"), Lang::Arabic);
        assert_eq!(Lang::from_code("arz"), Lang::EgyptianArabic);
        assert_eq!(Lang::from_code("unknown-xx"), Lang::English);
        for &lang in Lang::ALL {
            let t = Text::for_lang(lang);
            assert!(!t.open.is_empty(), "empty open label for {}", lang.code());
            assert_eq!(t.brand_launcher, "rgxy");
        }
    }

    /// The index's two advanced rows have their words in both languages,
    /// and the sentences the deletion answers with are two: one for what was
    /// removed, one for nothing. A row whose word one language lacked would
    /// be a blank row for the other.
    #[test]
    fn the_index_rows_have_their_words_in_both_languages() {
        let english = Text::for_lang(Lang::English);
        let portuguese = Text::for_lang(Lang::Portuguese);
        assert_eq!(english.settings_index_info, "index");
        assert_eq!(portuguese.settings_index_info, "índice");
        assert_eq!(
            english.settings_index_delete,
            "delete the index and rebuild"
        );
        assert_eq!(
            portuguese.settings_index_delete,
            "apagar o índice e reconstruir"
        );
        assert_eq!(english.index_none, "there is no index");
        assert_eq!(portuguese.index_none, "não há índice");
        // The row beside the deletion, and the three sentences it can
        // answer with: what it rebuilt, why it could not, and that there
        // is nothing to rebuild.
        assert_eq!(english.settings_index_sync, "sync the index now");
        assert_eq!(portuguese.settings_index_sync, "sincronizar o índice agora");
        assert!(english.index_synced.contains("{}"));
        assert!(portuguese.index_synced.contains("{}"));
        assert!(english.index_sync_failed.contains("{}"));
        assert!(portuguese.index_sync_failed.contains("{}"));
        assert_ne!(english.index_sync_none, english.index_synced);
        assert!(!english.index_sync_refused.is_empty());
        assert!(!portuguese.index_sync_refused.is_empty());
        // The deletion's answers: one file and several are two words, and
        // "nothing" is a sentence of its own.
        assert_eq!(english.index_file_one, "{} file");
        assert_eq!(english.index_files_many, "{} files");
        assert_eq!(portuguese.index_file_one, "{} ficheiro");
        assert_eq!(portuguese.index_files_many, "{} ficheiros");
        assert!(english.index_deleted.contains("{}"));
        assert!(english.index_delete_failed.contains("{}"));
        assert!(portuguese.index_delete_failed.contains("{}"));
        assert_ne!(english.index_deleted_nothing, english.index_none);
    }

    /// The bundle's two rows and the four sentences around them, in both
    /// languages: the export names the path it wrote, the import says it
    /// replaced both parts, and the refusal says nothing was changed.
    #[test]
    fn the_bundle_rows_have_their_words_in_both_languages() {
        let english = Text::for_lang(Lang::English);
        let portuguese = Text::for_lang(Lang::Portuguese);
        assert_eq!(english.settings_export, "export settings and stars");
        assert_eq!(
            portuguese.settings_export,
            "exportar configurações e estrelas"
        );
        assert_eq!(english.settings_import, "import settings and stars");
        assert_eq!(
            portuguese.settings_import,
            "importar configurações e estrelas"
        );
        // The export's answer names the file it wrote.
        assert!(english.settings_exported.contains("{path}"));
        assert!(portuguese.settings_exported.contains("{path}"));
        // The import's answer says both parts were replaced, not merged.
        assert!(english.settings_imported.contains("replaced"));
        assert!(english.settings_imported.contains("{path}"));
        assert!(portuguese.settings_imported.contains("substituíram"));
        // The refusal says the machine is as it was, in the same sentence.
        assert!(
            english
                .settings_import_refused
                .contains("nothing was changed")
        );
        assert!(english.settings_import_refused.contains("{reason}"));
        assert!(
            portuguese
                .settings_import_refused
                .contains("nada foi alterado")
        );
        // And the counted noun the two sentences carry.
        assert_eq!(english.star_one, "1 star");
        assert_eq!(portuguese.star_one, "1 estrela");
        assert_eq!(english.star_many, "{} stars");
        assert_eq!(portuguese.star_many, "{} estrelas");
    }

    /// The advanced mode's words are in the table, in both languages: a
    /// word that only one language had would be a blank row for the other.
    #[test]
    fn the_advanced_rows_have_their_words_in_both_languages() {
        let english = Text::for_lang(Lang::English);
        let portuguese = Text::for_lang(Lang::Portuguese);
        assert_eq!(english.settings_advanced, "advanced");
        assert_eq!(portuguese.settings_advanced, "avançado");
        assert_eq!(
            english.settings_stop_daemon,
            "stop the daemon and close every searchd"
        );
        assert_eq!(
            portuguese.settings_stop_daemon,
            "parar o daemon e fechar todos os searchd"
        );
        // The stop with the administrator's rights: the four outcomes of
        // the elevated run, and the refusal, are five different sentences
        // in each language.
        assert_eq!(
            english.elevation_everything_free,
            "the service is stopped and no searchd of this installation is running"
        );
        assert_eq!(
            portuguese.elevation_everything_free,
            "o serviço está parado e nenhum searchd desta instalação está a correr"
        );
        assert!(
            english
                .elevation_refused
                .starts_with("the elevation was refused")
        );
        assert!(
            portuguese
                .elevation_refused
                .starts_with("a elevação foi recusada")
        );
        assert!(
            english
                .elevation_service_free_only
                .contains("still running")
        );
        assert_ne!(
            english.elevation_service_free_only,
            english.elevation_neither_free
        );
        assert_eq!(english.state_on, "on");
        assert_eq!(portuguese.state_on, "ligado");
        assert_eq!(english.state_off, "off");
        assert_eq!(portuguese.state_off, "desligado");
        // And the star's own two rows: the panel's and the help's.
        assert_eq!(english.settings_key_star, "star");
        assert_eq!(portuguese.settings_key_star, "estrela");
        assert!(!english.help_star.is_empty());
        assert_ne!(english.help_star, portuguese.help_star);
        // And what the line says when the star key did something.
        assert_eq!(english.notice_starred, "starred: {path}");
        assert_eq!(portuguese.notice_starred, "com estrela: {path}");
        assert_eq!(english.notice_unstarred, "the star was taken away: {path}");
        assert_eq!(portuguese.notice_unstarred, "a estrela foi tirada: {path}");
    }

    /// The fast scroll's row has its words in the table, in both
    /// languages: a word that only one language had would be a blank row
    /// for the other.
    #[test]
    fn the_fast_scroll_row_has_its_words_in_both_languages() {
        let english = Text::for_lang(Lang::English);
        let portuguese = Text::for_lang(Lang::Portuguese);
        assert_eq!(english.settings_scroll_fast, "fast scroll");
        assert_eq!(portuguese.settings_scroll_fast, "scroll rápido");
    }

    /// The two languages are not the same table.
    #[test]
    fn the_two_languages_are_not_the_same_table() {
        // A table that was copied into both columns would compile and
        // would ship the wrong language to half the users.
        assert_ne!(Text::ENGLISH.open, Text::PORTUGUESE.open);
        assert_ne!(Text::ENGLISH.placeholder, Text::PORTUGUESE.placeholder);
        assert_eq!(Text::ENGLISH.rgx, Text::PORTUGUESE.rgx);
    }

    #[test]
    fn the_brand_says_the_name_of_the_program_that_shows_the_interface() {
        // The launcher has two faces — the floating window and the
        // terminal — and one name, and the window's title carries it, so
        // the terminal's header carries it too.
        assert_eq!(Brand::Launcher.word(Text::for_lang(Lang::English)), "rgxy");
        assert_eq!(Brand::Index.word(Text::for_lang(Lang::English)), "zen-rs");

        // A name is a name in every language.
        assert_eq!(
            Brand::Launcher.word(Text::for_lang(Lang::Portuguese)),
            "rgxy"
        );
        assert_eq!(
            Brand::Index.word(Text::for_lang(Lang::Portuguese)),
            "zen-rs"
        );
    }

    #[test]
    fn the_text_is_the_table_of_the_language() {
        assert_eq!(text(Lang::Portuguese).open, "Abrir");
        assert_eq!(no_daemon(Lang::Portuguese), "sem ligação ao daemon");
        assert_eq!(
            no_daemon(Lang::English).to_string(),
            "no connection to the daemon"
        );
    }

    /// A counted thing is said in the number's own number.
    ///
    /// English and Portuguese have two words for it: one is "1 result" and
    /// more are "2 results". A vocabulary that knows only the plural says
    /// "1 results" — a line that says one thing and means another, and the
    /// count is the one thing the user reads.
    ///
    /// The number is a `u128` inside, because the counts are not all the
    /// same size: the launcher's counts are a `usize` and a file's size is
    /// a `u64` — and a size that did not fit the smaller one would be a
    /// wrong fact, which is worse than no fact.
    #[test]
    fn a_count_is_spelled_in_its_own_number() {
        let english = Text::for_lang(Lang::English);
        assert_eq!(
            counted(1u64, Lang::English, english.result, english.results),
            "1 result"
        );
        assert_eq!(
            counted(2u64, Lang::English, english.result, english.results),
            "2 results"
        );
        assert_eq!(
            counted(1_234u64, Lang::English, english.result, english.results),
            "1,234 results"
        );
        let portuguese = Text::for_lang(Lang::Portuguese);
        assert_eq!(
            counted(
                1u64,
                Lang::Portuguese,
                portuguese.result,
                portuguese.results
            ),
            "1 resultado"
        );
        assert_eq!(
            counted(
                2u64,
                Lang::Portuguese,
                portuguese.result,
                portuguese.results
            ),
            "2 resultados"
        );
        // And the number is the model's own spelling: the Portuguese groups
        // with a dot, the English with a comma.
        assert_eq!(
            counted(
                1_234u64,
                Lang::Portuguese,
                portuguese.result,
                portuguese.results
            ),
            "1.234 resultados"
        );
    }

    /// An answer that stopped at the limit says how many it showed and that
    /// there are more, in the words the owner chose.
    ///
    /// The number keeps its own noun: one shown is one, and Portuguese says
    /// so where English's "shown" does not change. A sentence that said "50
    /// results" about a list cut at fifty would claim to be the whole of it.
    #[test]
    fn an_answer_that_stopped_at_the_limit_says_so_in_its_own_words() {
        let english = Text::for_lang(Lang::English);
        let portuguese = Text::for_lang(Lang::Portuguese);
        assert_eq!(
            counted(
                50u64,
                Lang::English,
                english.shown_more_one,
                english.shown_more
            ),
            "50 shown · there are more"
        );
        assert_eq!(
            counted(
                50u64,
                Lang::Portuguese,
                portuguese.shown_more_one,
                portuguese.shown_more
            ),
            "50 mostrados · há mais"
        );
        assert_eq!(
            counted(
                1u64,
                Lang::English,
                english.shown_more_one,
                english.shown_more
            ),
            "1 shown · there are more"
        );
        assert_eq!(
            counted(
                1u64,
                Lang::Portuguese,
                portuguese.shown_more_one,
                portuguese.shown_more
            ),
            "1 mostrado · há mais"
        );
    }

    /// A number the reader can read: the digits in threes.
    ///
    /// The separator is the language's: a number spelled the other way
    /// round is a number the reader has to read twice.
    #[test]
    fn a_count_is_grouped_in_threes() {
        assert_eq!(thousands(0, Lang::English), "0");
        assert_eq!(thousands(999, Lang::English), "999");
        assert_eq!(thousands(1_000, Lang::English), "1,000");
        assert_eq!(thousands(5_151_234, Lang::English), "5,151,234");
        assert_eq!(thousands(1_226, Lang::Portuguese), "1.226");
    }

    #[test]
    fn cloud_placeholder_preview_is_localised() {
        assert!(cloud_placeholder_preview(Lang::English).contains("cloud placeholder"));
        assert!(cloud_placeholder_preview(Lang::Portuguese).contains("nuvem"));
    }

    #[test]
    fn packed_locales_decode_distinct_native_strings_for_all_126_languages() {
        assert_eq!(Lang::ALL.len(), 126);
        let en = Text::for_lang(Lang::English);
        for &lang in Lang::ALL {
            let t = Text::for_lang(lang);
            assert!(!t.open.is_empty(), "{lang:?} open empty");
            assert!(
                !t.settings_language.is_empty(),
                "{lang:?} settings_language empty"
            );
            assert!(
                t.language_status.contains("{}"),
                "{lang:?} lost {{}} placeholder: {}",
                t.language_status
            );
        }
        for lang in [
            Lang::Spanish,
            Lang::French,
            Lang::German,
            Lang::Japanese,
            Lang::Chinese,
            Lang::Hindi,
            Lang::Arabic,
            Lang::Russian,
            Lang::Swahili,
            Lang::Yoruba,
            Lang::Quechua,
        ] {
            let t = Text::for_lang(lang);
            assert_ne!(
                t.open, en.open,
                "{lang:?} should decode a translated open label, not English fallback"
            );
            assert_ne!(
                t.settings_language, en.settings_language,
                "{lang:?} should decode a translated settings_language, not English fallback"
            );
        }
    }

    /// A word in the table that nobody reads is a word no user will see.
    ///
    /// The word about the index's read-only mode was one: it spoke about
    /// the mode of the index, and no crate in the tree read it. It is gone,
    /// and this holds it gone — the table is a two-language vocabulary, and
    /// a word in it that no user can read is a word that costs two
    /// translations and says nothing.
    ///
    /// The word is spelled in pieces, so that this test's own text is not
    /// the text it looks for.
    /// The table carries no word that nobody reads.
    ///
    /// Every needle is built from fragments, so this test's own text is not
    /// what it looks for: the table is read whole, tests included.
    #[test]
    fn the_table_carries_no_word_that_nobody_reads() {
        let words = [
            concat!("index", "_read_", "only"),
            concat!("will", "_use_", "rgx"),
            concat!("could", "_not_open_", "the_result"),
            concat!("hotkey", "_not_installed_", "no_permission"),
            concat!("global", "_shortcut"),
        ];
        let table = include_str!("text.rs");
        for word in words {
            assert!(
                !table.contains(word),
                "the table carries a word that nobody reads: {word}"
            );
        }
    }
}
