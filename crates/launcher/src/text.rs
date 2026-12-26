// SPDX-License-Identifier: AGPL-3.0-only

//! Localized UI strings for the launcher (`no_std`, no external deps).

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

/// `#![no_std]` spin-lock ensuring each non-inline locale decodes at most once.
static CACHE_INIT_LOCK: AtomicBool = AtomicBool::new(false);

impl Lang {
    /// All shipped languages (>= 10M native speakers plus legacy `rgy_core::lang::LangId`).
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

    /// Parse a BCP-47 / POSIX `LC_ALL` / ISO 639 code; `None` if unknown or `"auto"`.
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

/// Group digits in threes using the language's separator (e.g. `5,151,234` or `5.151.234`).
pub fn thousands(n: usize, lang: Lang) -> String {
    grouped(n as u64, lang)
}

/// Group `u64` digits in threes using the language's separator.
pub fn thousands_u64(n: u64, lang: Lang) -> String {
    grouped(n, lang)
}

/// Group `u64` digits in threes (`u64` avoids truncating file sizes on 32-bit targets).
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

/// Format a singular/plural string (`one` if `count == 1`, else `many`), replacing `{}` with grouped `count`.
pub fn counted(count: u64, lang: Lang, one: &'static str, many: &'static str) -> String {
    let word = if count == 1 { one } else { many };
    word.replace("{}", &grouped(count, lang))
}

/// Shared answer count sentence (X1): searching (partial), miss naming `question`, full count, or capped.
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

            /// Materialize a `'static` [`Text`] from a decoded locale block, inheriting empty fields from `fallback`.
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

            /// Return the [`Text`] table for `lang` (`O(1)` const for English/Portuguese;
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
    // Shown on first install while the service builds its initial index.
    daemon_first_index => "the daemon is starting; its first index is being built",
        "o daemon está a arrancar; o primeiro índice está a ser construído";
    daemon_slow => "the daemon did not answer in time: {e}", "o daemon não respondeu a tempo: {e}";
    daemon_bad => "the daemon answered badly: {e}", "o daemon respondeu mal: {e}";
    no_daemon_in => "no daemon in {}; {}", "sem daemon em {}; {}";
    // Keep scope path last so long paths do not truncate index status.
    local_names_in => "names are searched locally ({}); content search needs the daemon; scope: {}",
        "os nomes são buscados localmente ({}); a busca de conteúdo precisa do daemon; escopo: {}";
    // `{}` = age, `{}` = counted entry string.
    local_cached => "index read from disk, {} old, {}",
        "índice lido do disco, com {}, {}";
    // {} = age, {} = the entries.
    local_scanned => "index built, {} old, {}",
        "índice construído, com {}, {}";
    // `{}` = index build or cache-read duration (not query time).
    local_built_short => "built in {}", "construído em {}";
    local_read_short => "cache read in {}", "cache lido em {}";
    local_preparing => "Preparing local index…", "Preparando o índice local…";
    local_building => "Building local index…", "Construindo o índice local…";
    // Shown only when no background warm-up task is running.
    local_unread => "not scanned yet: the first search builds it",
        "ainda não varrido: a primeira busca constrói-o";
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

    // Field status line; `{}` is the query.
    no_results_for => "no results for “{}”", "sem resultados para “{}”";
    no_results_tab_hint => "tab “{tab}” filters {filters} · Ctrl+Tab to switch",
        "aba “{tab}” filtra {filters} · Ctrl+Tab para trocar";
    no_starred_files => "no starred files yet · press Ctrl+D on a result to star it",
        "nenhum ficheiro favorito · pressione Ctrl+D num resultado para marcar";
    empty_hint => "type to search · / for commands · F1 for the keys",
        "escreva para procurar · / para comandos · F1 para as teclas";

    // --- the help panel ------------------------------------------------------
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
    daemon_hint => "/daemon starts it", "/daemon liga-o";
    daemon_starting => "starting the daemon…", "a iniciar o daemon…";
    daemon_started => "the daemon is starting; the field answers as soon as it is up",
        "o daemon está a iniciar; o campo responde assim que ele estiver de pé";
    daemon_start_refused => "the daemon could not be registered:", "o daemon não pôde ser registado:";
    daemon_tool_missing => "rgy-autostart is not beside the launcher, so the daemon cannot be started from here",
        "o rgy-autostart não está ao lado do launcher, por isso o daemon não pode ser ligado daqui";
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

    // Header product names (invariant across locales).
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
    tray_tip => "rgxy — search files, apps or commands",
        "rgxy — buscar arquivos, apps ou comandos";
    // Unselectable menu header; invariant across locales.
    tray_title => "rgy", "rgy";
    tray_search => "Search", "Buscar";
    tray_settings => "Settings", "Configurações";
    tray_edit_json => "Edit settings.json", "Editar settings.json";
    tray_quit => "Quit", "Sair";

    // --- the terminal's own words --------------------------------------------
    terminal_open => "print the path", "imprime o caminho";
    terminal_open_folder => "the folder that holds it", "a pasta que o contém";
    terminal_copy_path => "the path, to copy", "o caminho, para copiar";
    terminal_preview => "the first lines of the file", "as primeiras linhas do ficheiro";
    terminal_menu => "this list", "esta lista";
    terminal_settings => "the settings, in the file", "as configurações, no ficheiro";
    notice_daemon => "start the daemon with: rgy-autostart install",
        "inicie o daemon com: rgy-autostart install";
    terminal_settings_file => "the settings live in {}", "as configurações vivem em {}";
    notice_keys => "keys", "teclas";
    notice_quit => "asks whether to leave the session",
        "pergunta se sai da sessão";
    notice_close_panel => "closes the panel, then asks before the session ends",
        "fecha o painel, depois pergunta antes de a sessão terminar";
    notice_quit_title => "leave rgy?", "sair do rgy?";
    notice_quit_body => "the terminal will go back to the shell",
        "o terminal volta para a shell";
    notice_quit_hint => "← → · y leave · n stay · Esc stays",
        "← → · y sai · n fica · Esc fica";
    quit_leave => "leave", "sair";
    quit_stay => "stay", "ficar";
    command_palette_help => "↑ ↓ choose · Tab completes · Enter runs · Esc closes",
        "↑ ↓ escolhe · Tab completa · Enter executa · Esc fecha";
    notice_unknown_command => "unknown command", "comando desconhecido";

    notice_nothing => "nothing to act on", "nada sobre o que agir";
    notice_folder_title => "folder", "pasta";
    notice_folder => "the terminal cannot open a folder — this is the one that holds it:",
        "o terminal não abre uma pasta — esta é a que a contém:";
    notice_copy_title => "copy", "copiar";
    notice_copy => "the terminal has no clipboard — copy the path from here:",
        "o terminal não tem área de transferência — copie o caminho daqui:";
    notice_preview_title => "preview — {}", "pré-visualização — {}";

    // --- the terminal's actions, really carried out -------------------------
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

    terminal_type_to_search => "type to search", "escreva para procurar";

    terminal_prose_search => "type to search · / commands · F1 keys",
        "escreva para buscar · / comandos · F1 teclas";

    // Keep unknown distinct from 0 when a source cannot report its index size.
    terminal_files_and_folders => "{} files and folders", "{} ficheiros e pastas";
    terminal_file_and_folder => "{} file or folder", "{} ficheiro ou pasta";
    terminal_count_unknown => "count not known", "contagem desconhecida";

    // --- the window's own words -------------------------------------------------
    searching => "searching…", "procurando…";
    results => "{} results", "{} resultados";
    result => "{} result", "{} resultado";
    // Separate singular/plural because Portuguese inflects "mostrado(s)".
    shown_more => "{} shown · there are more", "{} mostrados · há mais";
    shown_more_one => "{} shown · there are more", "{} mostrado · há mais";
    // `TV` is the pack-store marker; invariant across locales (X4).
    cloud_tag => "[cloud]", "[nuvem]";
    pack_store_mark => "TV", "TV";
    of_query => "of \"{query}\"", "de \"{query}\"";
    layer_names => "names", "nomes";
    layer_content => "content", "conteúdo";
    reading => "reading…", "a ler…";
    worker_died => "the thread that asks the daemon died",
        "a thread que pergunta ao daemon morreu";
    rgx_ended_badly => "rgx ended badly: {e}", "o rgx terminou mal: {e}";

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

    // Latency labels (percentiles invariant across locales).
    latency_first => "first", "primeiro";
    latency_avg => "avg", "méd";
    latency_p50 => "p50", "p50";
    latency_p90 => "p90", "p90";

    // --- the commands the user types -----------------------------------------
    write_a_command => "write a command: /open, /folder, /copy, /preview, /menu, /settings, /daemon, /terminal, /copy-name, /copy-folder, /stars, /theme, /edit, /copy-content, /save-tab, /new-tab, /edit-tab, /dup-tab, /reopen-tab, /pin-tab, /close-other-tabs, /mode, /split, /ignore, /vision, /adapt",
        "escreva um comando: /open, /folder, /copy, /preview, /menu, /settings, /daemon, /terminal, /copy-name, /copy-folder, /stars, /theme, /edit, /copy-content, /save-tab, /new-tab, /edit-tab, /dup-tab, /reopen-tab, /pin-tab, /close-other-tabs, /mode, /split, /ignore, /vision, /adapt";
    unknown_command => "unknown command: /{name}", "comando desconhecido: /{name}";

    // --- the settings panel --------------------------------------------------
    settings => "Settings", "Configurações";
    settings_theme => "theme", "tema";
    settings_width => "width", "largura";
    settings_rows => "rows", "linhas";
    settings_position => "position", "posição";
    settings_alpha => "translucency", "transparência";
    settings_zoom => "zoom", "zoom";
    settings_tabs => "tabs", "abas";
    settings_plus => "the + of the tabs", "o + das abas";
    settings_tab_keep_query => "keep query per tab", "manter busca por aba";
    // Serialized config values remain `left` and `right`.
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
    // Lines moved per Ctrl+wheel notch.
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
    settings_advanced => "advanced", "avançado";
    settings_stop_daemon => "stop the daemon and close every searchd",
        "parar o daemon e fechar todos os searchd";
    settings_index_info => "index", "índice";
    settings_index_delete => "delete the index and rebuild", "apagar o índice e reconstruir";
    settings_index_delete_confirm => "press Enter or → again to delete",
        "pressione Enter ou → novamente para apagar";
    settings_index_deleting => "deleting index…", "apagando o índice…";
    settings_index_sync => "sync the index now", "sincronizar o índice agora";
    index_synced => "index rebuilt: {}", "índice reconstruído: {}";
    index_sync_failed => "the index could not be rebuilt: {}",
        "o índice não pôde ser reconstruído: {}";
    index_sync_none => "there is no index to rebuild", "não há índice para reconstruir";
    index_sync_refused => "the terminal cannot rebuild an index it does not own",
        "o terminal não pode reconstruir um índice que não possui";
    // Import replaces (never merges) settings and stars.
    settings_export => "export settings and stars", "exportar configurações e estrelas";
    settings_import => "import settings and stars", "importar configurações e estrelas";
    settings_import_confirm => "press Enter or → again to replace settings and stars",
        "pressione Enter ou → novamente para substituir configurações e estrelas";
    settings_exported => "settings and {} exported to {path}",
        "configurações e {} exportadas para {path}";
    settings_imported => "imported: the settings and the {} from {path} replaced what was here",
        "importado: as configurações e as {} de {path} substituíram o que aqui estava";
    settings_import_refused => "nothing was imported, and nothing was changed: {reason}",
        "nada foi importado, e nada foi alterado: {reason}";
    star_one => "1 star", "1 estrela";
    star_many => "{} stars", "{} estrelas";
    index_none => "there is no index", "não há índice";
    index_deleted => "deleted: {}",
        "apagado: {}";
    index_deleted_nothing => "nothing to delete: the index was already gone",
        "nada para apagar: o índice já lá não estava";
    index_delete_failed => "the index was not deleted: {}",
        "o índice não foi apagado: {}";
    index_file_one => "{} file", "{} ficheiro";
    index_files_many => "{} files", "{} ficheiros";
    // Elevated child has no captured pipe, so messages report outcome only.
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
    wayland_no_gdbus => "the Wayland hotkey portal needs gdbus, which is not installed; bind a key to `rgxy --toggle` in your compositor",
        "o portal de atalhos do Wayland precisa do gdbus, que não está instalado; associe uma tecla a `rgxy --toggle` no seu compositor";
    wayland_no_portal => "this Wayland session has no GlobalShortcuts portal; bind a key to `rgxy --toggle` in your compositor",
        "esta sessão Wayland não tem o portal GlobalShortcuts; associe uma tecla a `rgxy --toggle` no seu compositor";
    wayland_bind_refused => "the Wayland portal refused the hotkey; bind a key to `rgxy --toggle` in your compositor",
        "o portal Wayland recusou o atalho; associe uma tecla a `rgxy --toggle` no seu compositor";
    wayland_portal_lost => "the Wayland portal stopped answering, so the hotkey is off; bind a key to `rgxy --toggle` in your compositor",
        "o portal Wayland deixou de responder, por isso o atalho está desligado; associe uma tecla a `rgxy --toggle` no seu compositor";
    // `{reason}` carries the contrast gate's untranslated ratio detail.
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
    settings_tab_search => "Search", "Busca";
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
    desc_hotkey => "Global shortcut (Alt+Space, combos, double-tap); Enter opens picker",
        "Atalho global (Alt+Space, combos, duplo-toque); Enter abre seletor";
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
    action_status_word => "status", "estado";
    action_rgy_word => "rgy command", "comando rgy";
    status_index => "index: {}", "índice: {}";
    status_daemon_on => "daemon: connected", "daemon: ligado";
    status_daemon_off => "daemon: no connection", "daemon: sem ligação";
    status_layer => "layer: {}", "camada: {}";
    status_backend => "content backend: {}", "backend do conteúdo: {}";
    status_pack_store => "pack store: {}", "pack store: {}";
    status_yes => "yes", "sim";
    status_none => "(nothing)", "(nada)";
    rgy_needs_arguments => "the rgy command needs arguments (e.g. /rgy status)",
        "o comando rgy precisa de argumentos (ex.: /rgy status)";
    // A field is appended after the last one and is never inserted above it:
    // its index here is the key of every translation catalog
    // (`scripts/i18n/EGM.md`).
    daemon_stop_refused => "the daemon was not stopped", "o daemon não foi parado";
}

/// Program owning the displayed UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Brand {
    Launcher,
    Index,
}

impl Brand {
    /// Program name from `text` (invariant across locales).
    pub fn word(self, text: &Text) -> &'static str {
        match self {
            Brand::Launcher => text.brand_launcher,
            Brand::Index => text.brand_index,
        }
    }
}

/// Replace positional `{}` placeholders in order; named `{key}` placeholders are left for callers.
pub fn fill(sentence: &str, holes: &[&str]) -> String {
    let mut out = sentence.to_string();
    for hole in holes {
        out = out.replacen("{}", hole, 1);
    }
    out
}

impl Text {
    /// Base English string table.
    pub fn english() -> &'static Text {
        &Text::ENGLISH
    }

    /// The words in Portuguese.
    pub fn portuguese() -> &'static Text {
        &Text::PORTUGUESE
    }
}

/// String table for `lang`.
pub fn text(lang: Lang) -> &'static Text {
    lang.text()
}

pub fn no_daemon(lang: Lang) -> &'static str {
    Text::for_lang(lang).no_daemon
}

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

/// Preview placeholder for cloud-only files (avoids triggering download).
pub fn cloud_placeholder_preview(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => {
            "arquivo na nuvem (placeholder) — armazenado apenas online (abra o arquivo para baixar)"
        }
        _ => "cloud placeholder — stored online only (open file to download and view)",
    }
}

pub fn max_results_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "máximo de resultados",
        _ => "max results",
    }
}

pub fn max_results_desc(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Máximo de itens retornados por busca (10–100.000; results.limit)",
        _ => "Maximum items returned per search (10–100,000; results.limit)",
    }
}

pub fn adapter_policy_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "política de adapters",
        _ => "adapter policy",
    }
}

pub fn calculator_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "CAS",
        _ => "CAS",
    }
}

pub fn calculator_desc(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => {
            "Detecta expressões matemáticas e CAS automaticamente e exibe o painel selecionável no preview"
        }
        _ => "Auto-detect math & CAS expressions and show the selectable CAS pane in preview",
    }
}

/// Compact header hint rendered inside the CAS preview pane.
pub fn calc_header_hint(lang: Lang, results_focused: bool) -> &'static str {
    match (lang, results_focused) {
        (Lang::Portuguese, true) => "resultados · Shift+Setas seleciona · Ctrl+C copia · Tab volta",
        (Lang::Portuguese, false) => "Enter nova linha · Ctrl+Enter/Ctrl+C copia · Tab resultados",
        (_, true) => "results · Shift+Arrows select · Ctrl+C copy · Tab input",
        (_, false) => "Enter new line · Ctrl+Enter/Ctrl+C copy · Tab results",
    }
}

/// Header hint shown while the CAS plot canvas has keyboard focus.
pub fn calc_plot_focus_hint(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => {
            "gráfico · Ctrl+C copia · Ctrl+Shift+C SVG · duplo clique reseta · Esc volta"
        }
        _ => "plot · Ctrl+C copy · Ctrl+Shift+C SVG · double-click reset · Esc back",
    }
}

pub fn cas_theme_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "tema do CAS",
        _ => "CAS theme",
    }
}

pub fn cas_theme_desc(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => {
            "Tema independente para o painel CAS (herdar segue o tema principal do RGXY)"
        }
        _ => "Independent color theme for the CAS pane (inherit follows RGXY's main theme)",
    }
}

pub fn cas_theme_inherit(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "herdar (RGXY)",
        _ => "inherit (RGXY)",
    }
}

pub fn cas_theme_applied(lang: Lang, name: &str) -> alloc::string::String {
    match lang {
        Lang::Portuguese => alloc::format!("Tema do CAS alterado para {name}"),
        _ => alloc::format!("CAS theme set to {name}"),
    }
}

pub fn cas_syntax_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "paleta de sintaxe do CAS",
        _ => "CAS syntax palette",
    }
}

pub fn cas_syntax_desc(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => {
            "Paleta estilo editor de código para números, comandos, operadores e resultados no CAS"
        }
        _ => {
            "Code-editor syntax color palette for numbers, commands, operators, and results in CAS"
        }
    }
}

pub fn cas_syntax_applied(lang: Lang, name: &str) -> alloc::string::String {
    match lang {
        Lang::Portuguese => alloc::format!("Paleta de sintaxe do CAS alterada para {name}"),
        _ => alloc::format!("CAS syntax palette set to {name}"),
    }
}

pub fn calc_decimal_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "separador decimal",
        _ => "decimal point",
    }
}

pub fn calc_decimal_desc(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => {
            "Auto segue o idioma da aba/interface; escolha Ponto (.) ou Vírgula (,) para desativar o idioma"
        }
        _ => "Auto follows tab/UI language; pick Dot (.) or Comma (,) to override language",
    }
}

pub fn calc_decimal_value(lang: Lang, mode: crate::settings::DecimalPoint) -> &'static str {
    match (lang, mode) {
        (Lang::Portuguese, crate::settings::DecimalPoint::Auto) => "auto (idioma)",
        (Lang::Portuguese, crate::settings::DecimalPoint::Dot) => "ponto (.)",
        (Lang::Portuguese, crate::settings::DecimalPoint::Comma) => "vírgula (,)",
        (_, crate::settings::DecimalPoint::Auto) => "auto (language)",
        (_, crate::settings::DecimalPoint::Dot) => "dot (.)",
        (_, crate::settings::DecimalPoint::Comma) => "comma (,)",
    }
}

pub fn adapter_policy_desc(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => {
            "Escopo dos adapters rgx (source, render, both; libera SARIF/GeoJSON/DOT)"
        }
        _ => "rgx adapter view policy (source, render, both; enables SARIF/GeoJSON/DOT)",
    }
}

pub fn action_copy_chunk_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Copiar trecho semântico",
        _ => "Copy semantic chunk",
    }
}

pub fn action_doctor_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Diagnóstico (doctor)",
        _ => "Doctor diagnostics",
    }
}

pub fn action_status_label(lang: Lang) -> &'static str {
    Text::for_lang(lang).action_status_word
}

pub fn action_rgy_label(lang: Lang) -> &'static str {
    Text::for_lang(lang).action_rgy_word
}

pub fn action_adapters_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Catálogo de adapters",
        _ => "Adapters catalog",
    }
}

/// Short localized label for preview tab indicator (`Tab` cycles).
pub fn preview_tab_label(tab: crate::app::PreviewTab, lang: Lang) -> &'static str {
    match (tab, lang) {
        (crate::app::PreviewTab::Content, Lang::Portuguese) => "Conteúdo",
        (crate::app::PreviewTab::Content, _) => "Content",
        (crate::app::PreviewTab::Outline, Lang::Portuguese) => "Estrutura",
        (crate::app::PreviewTab::Outline, _) => "Outline",
        (crate::app::PreviewTab::Inspect, Lang::Portuguese) => "Metadados",
        (crate::app::PreviewTab::Inspect, _) => "Inspect",
    }
}

/// Label for the physical shortcut-recording row in the hotkey picker.
pub fn hotkey_record_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Gravar atalho (pressionar teclas...)",
        _ => "Record shortcut (press keys...)",
    }
}

/// Prompt shown while physically capturing a global hotkey combination.
pub fn hotkey_record_prompt(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Pressione a combinação desejada (ex.: Ctrl+Alt+K) · Esc cancela",
        _ => "Press the desired combination (e.g. Ctrl+Alt+K) · Esc cancels",
    }
}

/// Hint beside the first example of an open-value filter inside the new-tab dialog.
pub fn new_tab_type_any_value(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "digite qualquer valor",
        Lang::Spanish => "escribe cualquier valor",
        Lang::French => "saisir une valeur",
        Lang::German => "beliebigen Wert eingeben",
        _ => "type any value",
    }
}

/// Warning suffix when a tab filter ends with an empty key (e.g. `ext:`).
pub fn new_tab_filter_empty_warning(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "falta o valor",
        Lang::Spanish => "falta el valor",
        Lang::French => "valeur manquante",
        Lang::German => "Wert fehlt",
        _ => "missing value",
    }
}

/// Format prefix for an unknown tab filter key typo hint.
pub fn new_tab_filter_did_you_mean(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "quis dizer",
        Lang::Spanish => "quisiste decir",
        Lang::French => "vouliez-vous dire",
        Lang::German => "meintest du",
        _ => "did you mean",
    }
}

pub fn action_calc_copy_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Copiar folha CAS",
        _ => "Copy formatted CAS sheet",
    }
}

pub fn action_cas_theme_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Tema do CAS",
        _ => "CAS theme",
    }
}

pub fn action_cas_syntax_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Paleta de sintaxe do CAS",
        _ => "CAS syntax palette",
    }
}

pub fn action_cas_save_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Salvar rascunho CAS (.txt)",
        _ => "Save CAS draft (.txt)",
    }
}

pub fn action_cas_load_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Abrir cálculo CAS (.txt)",
        _ => "Open CAS calculation (.txt)",
    }
}

/// Compact tooltip shown when hovering the CAS header Load (`is_save == false`) or Save icon.
pub fn cas_icon_tooltip(is_save: bool, lang: Lang) -> &'static str {
    match (is_save, lang) {
        (false, Lang::Portuguese) => "Abrir rascunho / arquivo .txt",
        (true, Lang::Portuguese) => "Salvar rascunho em texto puro (.txt)",
        (false, _) => "Open draft / .txt file",
        (true, _) => "Save draft as plain text (.txt)",
    }
}

pub fn cas_plot_expand_tooltip(expanded: bool, lang: Lang) -> &'static str {
    match (expanded, lang) {
        (false, Lang::Portuguese) => "Expandir gráfico (Alt+G)",
        (true, Lang::Portuguese) => "Recolher gráfico (Alt+G)",
        (false, _) => "Expand plot (Alt+G)",
        (true, _) => "Collapse plot (Alt+G)",
    }
}

pub fn cas_plot_copy_tooltip(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Copiar gráfico (PNG · Shift: SVG)",
        _ => "Copy plot (PNG · Shift: SVG)",
    }
}

pub fn action_cas_plot_export_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Exportar gráfico do CAS (SVG/PNG)",
        _ => "Export CAS plot (SVG/PNG)",
    }
}

pub fn action_cas_plot_copy_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Copiar gráfico do CAS (PNG/SVG)",
        _ => "Copy CAS plot (PNG/SVG)",
    }
}

/// A line's diagnostic when its plot call is well formed and cannot be drawn.
pub(crate) fn plot_refusal(why: crate::cas_extras::PlotRefusal, lang: Lang) -> &'static str {
    use crate::cas_extras::PlotRefusal;
    match (why, lang) {
        (PlotRefusal::Arguments, Lang::Portuguese) => {
            "os argumentos não cabem na assinatura deste gráfico"
        }
        (PlotRefusal::Arguments, _) => "the arguments do not fit this plot's signature",
        (PlotRefusal::Reversed, Lang::Portuguese) => "o fim da faixa precisa vir depois do início",
        (PlotRefusal::Reversed, _) => "the range's end must come after its start",
        (PlotRefusal::TooNarrow, Lang::Portuguese) => {
            "a faixa é estreita demais para ser amostrada nesse tamanho"
        }
        (PlotRefusal::TooNarrow, _) => "the range is too narrow to be sampled at that size",
        (PlotRefusal::TooWide, Lang::Portuguese) => {
            "a faixa é mais larga do que os números com que o gráfico calcula"
        }
        (PlotRefusal::TooWide, _) => "the range is wider than the numbers the plot computes with",
        (PlotRefusal::NothingToDraw, Lang::Portuguese) => {
            "a curva não tem nenhum valor que o gráfico consiga desenhar nessa faixa"
        }
        (PlotRefusal::NothingToDraw, _) => "the curve has no value the plot can draw in that range",
    }
}

/// Compact text label shown inside CAS Load/Save buttons when `icons.style` is `text` or `hidden`.
pub fn cas_icon_text_label(is_save: bool, lang: Lang) -> &'static str {
    match (is_save, lang) {
        (false, Lang::Portuguese) => "Abrir",
        (true, Lang::Portuguese) => "Salvar",
        (false, _) => "Open",
        (true, _) => "Save",
    }
}

pub fn icon_style_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Estilo dos ícones",
        _ => "Icon style",
    }
}

pub fn icon_style_desc(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => {
            "Personaliza ícones das linhas e do CAS (system, minimal, classic, rounded, mono, text, hidden ou pacote em icons/)"
        }
        _ => {
            "Customize result row and CAS action icons (system, minimal, classic, rounded, mono, text, hidden, or custom pack in icons/)"
        }
    }
}

pub fn action_icons_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Personalizar ícones",
        _ => "Customize icons",
    }
}

pub fn icon_style_applied(lang: Lang, name: &str) -> alloc::string::String {
    match lang {
        Lang::Portuguese => alloc::format!("Estilo de ícones: {name}"),
        _ => alloc::format!("Icon style: {name}"),
    }
}

pub fn action_cas_skin_export_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Exportar skin CAS (.cas-theme)",
        _ => "Export CAS skin (.cas-theme)",
    }
}

pub fn action_cas_skin_import_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Importar / trocar skin CAS (.cas-theme)",
        _ => "Import / switch CAS skin (.cas-theme)",
    }
}

pub fn cas_skin_exported_notice(lang: Lang, name: &str, assets: usize) -> alloc::string::String {
    match lang {
        Lang::Portuguese => {
            alloc::format!("Skin CAS exportada: {name} ({assets} assets)")
        }
        _ => alloc::format!("CAS skin exported: {name} ({assets} assets)"),
    }
}

pub fn cas_skin_imported_notice(lang: Lang, name: &str, assets: usize) -> alloc::string::String {
    match lang {
        Lang::Portuguese => {
            alloc::format!("Skin CAS aplicada: {name} ({assets} assets)")
        }
        _ => alloc::format!("CAS skin applied: {name} ({assets} assets)"),
    }
}

pub fn cas_skin_error_notice(lang: Lang, reason: &str) -> alloc::string::String {
    match lang {
        Lang::Portuguese => alloc::format!("Erro na skin CAS: {reason}"),
        _ => alloc::format!("CAS skin error: {reason}"),
    }
}

/// Row label inside the CAS skin picker to browse for a `.cas-theme` file on disk.
pub fn cas_skin_browse_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Procurar arquivo .cas-theme…",
        _ => "Browse .cas-theme file…",
    }
}

/// Row label inside the CAS skin picker to export the current CAS setup as `.cas-theme`.
pub fn cas_skin_export_row_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Exportar skin atual como .cas-theme…",
        _ => "Export current skin as .cas-theme…",
    }
}

pub fn action_cas_latex_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Copiar folha CAS como LaTeX",
        _ => "Copy CAS sheet as LaTeX",
    }
}

pub fn action_cas_tokens_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Cores por token da sintaxe CAS",
        _ => "Per-token CAS syntax colors",
    }
}

pub fn action_icon_slots_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Personalizar slots de ícones",
        _ => "Customize icon slots",
    }
}

pub fn action_cas_skin_remove_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Remover skin CAS instalada",
        _ => "Remove installed CAS skin",
    }
}

pub fn cas_skin_removed_notice(lang: Lang, name: &str) -> alloc::string::String {
    match lang {
        Lang::Portuguese => alloc::format!("Skin CAS removida: {name}"),
        _ => alloc::format!("CAS skin removed: {name}"),
    }
}

pub fn cas_latex_copied_notice(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "LaTeX copiado",
        _ => "LaTeX copied",
    }
}

pub fn settings_tab_vision_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Cores",
        _ => "Vision",
    }
}

pub fn settings_tab_cas_label(_lang: Lang) -> &'static str {
    "CAS"
}

pub fn settings_tab_tabs_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Abas",
        _ => "Tabs",
    }
}

pub fn daemon_info_label(_lang: Lang) -> &'static str {
    "Daemon"
}

pub fn index_origin_service(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "serviço",
        _ => "service",
    }
}

pub fn index_origin_local(_lang: Lang) -> &'static str {
    "local"
}

pub fn index_service_readonly_note(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => {
            "O índice do serviço Windows (%ProgramData%\\rgy) é somente leitura; operando no cache local."
        }
        _ => {
            "Windows service index (%ProgramData%\\rgy) is read-only; operating on the local cache."
        }
    }
}

pub fn settings_refreshed(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Status do índice e do daemon atualizado.",
        _ => "Index and daemon status refreshed.",
    }
}

pub fn index_delete_stopping(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Parando o searchd e apagando o índice…",
        _ => "Stopping searchd and deleting index…",
    }
}

pub fn clean_cache_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Limpar caches de índice órfãos",
        _ => "Clean orphan index caches",
    }
}

pub fn clean_cache_confirm(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Pressione novamente para parar o searchd e remover caches órfãos",
        _ => "Press again to stop searchd and remove orphan caches",
    }
}

pub fn clean_cache_running(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Parando o searchd e limpando caches órfãos…",
        _ => "Stopping searchd and cleaning orphan caches…",
    }
}

pub fn clean_cache_none(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Nenhum cache .idx órfão encontrado.",
        _ => "No orphan .idx caches found.",
    }
}

pub fn clean_cache_done(lang: Lang, indexes: usize, files: usize, size: &str) -> String {
    match lang {
        Lang::Portuguese => alloc::format!(
            "Removido(s) {indexes} índice(s) órfão(s) ({files} ficheiro(s), {size})."
        ),
        _ => {
            alloc::format!("Removed {indexes} orphan index(es) ({files} file(s), {size}).")
        }
    }
}

pub fn clean_cache_failed(lang: Lang, reason: &str) -> String {
    match lang {
        Lang::Portuguese => alloc::format!("Falha ao limpar caches: {reason}"),
        _ => alloc::format!("Cache cleanup failed: {reason}"),
    }
}

pub fn index_path_copied(lang: Lang, path: &str) -> String {
    match lang {
        Lang::Portuguese => alloc::format!("Caminho do índice copiado: {path}"),
        _ => alloc::format!("Copied index path: {path}"),
    }
}

pub fn daemon_state_online(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "ativo",
        _ => "online",
    }
}

pub fn daemon_state_offline(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "offline",
        _ => "offline",
    }
}

pub fn daemon_feed_label(feed: &str, lang: Lang) -> &'static str {
    match (feed, lang) {
        ("live", Lang::Portuguese) => "ao vivo",
        ("live", _) => "live",
        ("gone", Lang::Portuguese) => "parado",
        ("gone", _) => "stopped",
        (_, Lang::Portuguese) => "sem monitor",
        (_, _) => "no watch",
    }
}

pub fn daemon_catchup_label(catch_up: &str, lang: Lang) -> &'static str {
    match (catch_up, lang) {
        ("replayed", Lang::Portuguese) => "journal",
        ("replayed", _) => "replayed",
        (_, Lang::Portuguese) => "relistado",
        (_, _) => "relisted",
    }
}

pub fn cas_font_fallback_tag(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "substituída",
        _ => "fallback",
    }
}

pub fn cas_font_mono_tag(_lang: Lang) -> &'static str {
    "mono"
}

pub fn cas_font_inherit_hint(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "segue tema/skin",
        _ => "follows theme/skin",
    }
}

pub fn cas_font_custom_hint(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "família personalizada",
        _ => "custom family",
    }
}

pub fn cas_font_applied(lang: Lang, name: &str) -> String {
    match lang {
        Lang::Portuguese => alloc::format!("Fonte do CAS definida como {name}."),
        _ => alloc::format!("CAS font set to {name}."),
    }
}

pub fn cas_font_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Fonte do CAS",
        _ => "CAS font",
    }
}

pub fn cas_font_desc(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => {
            "Fonte usada nas expressões e resultados do CAS (\"inherit\" segue o tema/skin .cas-theme; Enter para digitar qualquer fonte instalada)."
        }
        _ => {
            "Font family for CAS expressions and results (\"inherit\" follows the active .cas-theme skin; Enter to type any installed font)."
        }
    }
}

pub fn cas_font_size_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Tamanho da fonte do CAS",
        _ => "CAS font size",
    }
}

pub fn cas_font_size_desc(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Tamanho em pixels da fonte do CAS (auto segue o tema/skin; 10..28).",
        _ => "CAS font size in pixels (auto follows theme/skin; 10..28).",
    }
}

pub fn cas_plot_gpu_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Aceleração por GPU nos gráficos",
        _ => "GPU acceleration for plots",
    }
}

pub fn cas_plot_gpu_desc(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => {
            "Opcional e desligada por padrão. Usa OpenGL/EGL/WGL em runtime quando disponível, com fallback automático para CPU AA."
        }
        _ => {
            "Optional and off by default. Uses runtime OpenGL/EGL/WGL when available, with automatic AA CPU fallback."
        }
    }
}

pub fn cas_keep_open_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Manter barra aberta no CAS",
        _ => "Keep bar open in CAS",
    }
}

pub fn cas_keep_open_desc(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => {
            "Mantém a janela visível automaticamente ao clicar fora enquanto o CAS está ativo (desligue para voltar ao auto-hide normal)."
        }
        _ => {
            "Automatically keep the bar visible on blur while CAS is active (turn off to restore normal auto-hide)."
        }
    }
}

pub fn tab_keep_open_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "manter barra aberta (aba)",
        _ => "keep bar open (tab)",
    }
}

pub fn keep_open_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Manter barra aberta ao clicar fora",
        _ => "Keep bar open on blur",
    }
}

pub fn wheel_delta_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "wheel delta (linhas)",
        _ => "wheel delta (lines)",
    }
}

pub fn wheel_delta_desc(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => {
            "Linhas movidas por clique da rodinha do mouse (1 = linha a linha; padrão: 1)."
        }
        _ => "Lines moved per mouse wheel notch (1 = line by line; default: 1).",
    }
}

pub fn keep_open_desc(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => {
            "Mantém a janela visível ao clicar fora dela (sem auto-hide). Use Ctrl+Alt+= (ou Ctrl+Shift+P) na barra para alternar, ou Esc para ocultar."
        }
        _ => {
            "Keep the bar visible when clicking outside (disable auto-hide). Press Ctrl+Alt+= (or Ctrl+Shift+P) while focused to toggle, or Esc to hide."
        }
    }
}

pub fn action_keep_open_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Fixar / soltar barra (sem auto-hide)",
        _ => "Pin / unpin bar (keep open on blur)",
    }
}

pub fn keep_open_enabled_notice(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Barra fixada (não oculta ao clicar fora) · Ctrl+Alt+= para soltar",
        _ => "Bar pinned (stays open on blur) · Ctrl+Alt+= to unpin",
    }
}

pub fn keep_open_disabled_notice(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Auto-hide reativado (oculta ao clicar fora)",
        _ => "Auto-hide restored (hides on blur)",
    }
}

pub fn cas_saved_notice(lang: Lang, name: &str) -> alloc::string::String {
    match lang {
        Lang::Portuguese => alloc::format!("Rascunho CAS salvo: {name}"),
        _ => alloc::format!("CAS draft saved: {name}"),
    }
}

pub fn cas_loaded_notice(lang: Lang, name: &str) -> alloc::string::String {
    match lang {
        Lang::Portuguese => alloc::format!("Cálculo CAS aberto: {name}"),
        _ => alloc::format!("CAS calculation loaded: {name}"),
    }
}

pub fn cas_io_error_notice(lang: Lang, reason: &str) -> alloc::string::String {
    match lang {
        Lang::Portuguese => alloc::format!("Erro no rascunho CAS: {reason}"),
        _ => alloc::format!("CAS draft error: {reason}"),
    }
}

pub fn cas_empty_draft_notice(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Nada para salvar no CAS",
        _ => "Nothing to save in CAS",
    }
}

pub fn cas_no_drafts_notice(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Nenhum rascunho CAS salvo ainda",
        _ => "No saved CAS drafts yet",
    }
}

pub fn action_extract_member_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Extrair arquivo do pacote",
        _ => "Extract archive member",
    }
}

pub fn action_export_tab_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Exportar aba (.tabfilter)",
        _ => "Export tab (.tabfilter)",
    }
}

pub fn action_import_tab_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Importar aba (.tabfilter)",
        _ => "Import tab (.tabfilter)",
    }
}

pub fn action_export_all_tabs_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Exportar todas as abas (.tabpack)",
        _ => "Export all tabs (.tabpack)",
    }
}

pub fn action_tab_profile_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Perfis de abas (.tabpack)",
        _ => "Tab profiles (.tabpack)",
    }
}

pub fn action_project_tabs_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Abas do projeto (.rgy/tabs)",
        _ => "Project tabs (.rgy/tabs)",
    }
}

pub fn action_copy_tab_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Copiar aba (rgxy:// / .tabfilter)",
        _ => "Copy tab (rgxy:// / .tabfilter)",
    }
}

pub fn action_paste_tab_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Colar aba da área de transferência",
        _ => "Paste tab from clipboard",
    }
}

pub fn tabfilter_exported_notice(lang: Lang, path: &str) -> alloc::string::String {
    match lang {
        Lang::Portuguese => alloc::format!("Aba exportada: {path}"),
        _ => alloc::format!("Tab exported: {path}"),
    }
}

pub fn tabfilter_imported_notice(lang: Lang, label: &str) -> alloc::string::String {
    match lang {
        Lang::Portuguese => alloc::format!("Aba importada: {label}"),
        _ => alloc::format!("Tab imported: {label}"),
    }
}

pub fn tabfilter_replaced_notice(lang: Lang, label: &str, tab_num: usize) -> alloc::string::String {
    match lang {
        Lang::Portuguese => alloc::format!("Aba #{tab_num} atualizada: {label}"),
        _ => alloc::format!("Tab #{tab_num} updated: {label}"),
    }
}

pub fn tabfilter_switched_notice(lang: Lang, label: &str, tab_num: usize) -> alloc::string::String {
    match lang {
        Lang::Portuguese => alloc::format!("Aba existente #{tab_num}: {label}"),
        _ => alloc::format!("Switched to existing tab #{tab_num}: {label}"),
    }
}

pub fn tabfilter_error_notice(lang: Lang, reason: &str) -> alloc::string::String {
    match lang {
        Lang::Portuguese => alloc::format!("Erro no .tabfilter: {reason}"),
        _ => alloc::format!(".tabfilter error: {reason}"),
    }
}

/// Alert shown when an imported `.tabfilter` collides with an existing tab.
pub fn tabfilter_duplicate_alert(
    lang: Lang,
    incoming_label: &str,
    dup: &crate::tabfilter::DuplicateMatch,
) -> alloc::string::String {
    let num = dup.index + 1;
    let existing = &dup.existing_label;
    match (lang, dup.kind) {
        (Lang::Portuguese, crate::tabfilter::DuplicateKind::Exact) => alloc::format!(
            "Alerta: a aba \"{incoming_label}\" já existe (#{num} \"{existing}\", configuração idêntica) — escolha adicionar duplicada, abrir existente ou substituir"
        ),
        (Lang::Portuguese, crate::tabfilter::DuplicateKind::SameFilters) => alloc::format!(
            "Alerta: já existe uma aba com os mesmos filtros (#{num} \"{existing}\") — escolha adicionar \"{incoming_label}\" duplicada, abrir existente ou substituir"
        ),
        (Lang::Portuguese, crate::tabfilter::DuplicateKind::SameLabel) => alloc::format!(
            "Alerta: já existe uma aba chamada \"{existing}\" (#{num}, filtros diferentes) — escolha adicionar duplicada, abrir existente ou substituir"
        ),
        (_, crate::tabfilter::DuplicateKind::Exact) => alloc::format!(
            "Alert: tab \"{incoming_label}\" already exists (#{num} \"{existing}\", identical config) — choose add duplicate, switch, or replace"
        ),
        (_, crate::tabfilter::DuplicateKind::SameFilters) => alloc::format!(
            "Alert: a tab with the same filters already exists (#{num} \"{existing}\") — choose add \"{incoming_label}\" as duplicate, switch, or replace"
        ),
        (_, crate::tabfilter::DuplicateKind::SameLabel) => alloc::format!(
            "Alert: a tab named \"{existing}\" already exists (#{num}, different filters) — choose add duplicate, switch, or replace"
        ),
    }
}

/// Alert shown when the tab strip is full (`Tabs::MAX`) during `.tabfilter` import.
pub fn tabfilter_limit_alert(
    lang: Lang,
    incoming_label: &str,
    max: usize,
) -> alloc::string::String {
    match lang {
        Lang::Portuguese => alloc::format!(
            "Limite de {max} abas atingido ao importar \"{incoming_label}\" — substitua uma aba ou cancele"
        ),
        _ => alloc::format!(
            "Tab limit ({max}) reached importing \"{incoming_label}\" — replace a tab or cancel"
        ),
    }
}

/// Choice label: add the imported `.tabfilter` as a duplicate tab.
pub fn tabfilter_choice_add_duplicate(lang: Lang, dup_label: &str) -> alloc::string::String {
    match lang {
        Lang::Portuguese => alloc::format!("Adicionar duplicada como \"{dup_label}\""),
        _ => alloc::format!("Add as duplicate \"{dup_label}\""),
    }
}

/// Choice label: switch to the colliding existing tab.
pub fn tabfilter_choice_switch_existing(
    lang: Lang,
    tab_num: usize,
    existing_label: &str,
) -> alloc::string::String {
    match lang {
        Lang::Portuguese => alloc::format!("Ir para a aba existente #{tab_num} ({existing_label})"),
        _ => alloc::format!("Switch to existing tab #{tab_num} ({existing_label})"),
    }
}

/// Choice label: replace the colliding existing tab with the imported preset.
pub fn tabfilter_choice_replace_existing(
    lang: Lang,
    tab_num: usize,
    existing_label: &str,
) -> alloc::string::String {
    match lang {
        Lang::Portuguese => {
            alloc::format!("Substituir aba existente #{tab_num} ({existing_label})")
        }
        _ => alloc::format!("Replace existing tab #{tab_num} ({existing_label})"),
    }
}

/// Choice label: replace the active tab when the strip is full.
pub fn tabfilter_choice_replace_active(
    lang: Lang,
    tab_num: usize,
    active_label: &str,
) -> alloc::string::String {
    match lang {
        Lang::Portuguese => alloc::format!("Substituir aba ativa #{tab_num} ({active_label})"),
        _ => alloc::format!("Replace active tab #{tab_num} ({active_label})"),
    }
}

/// Choice label: cancel the `.tabfilter` import.
pub fn tabfilter_choice_cancel(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Cancelar importação",
        _ => "Cancel import",
    }
}

/// Row label inside the `.tabfilter` picker to browse for a file on disk.
pub fn tabfilter_browse_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Procurar arquivo .tabfilter…",
        _ => "Browse .tabfilter file…",
    }
}

/// Row label inside the `.tabfilter` picker to export the active tab.
pub fn tabfilter_export_row_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Exportar aba ativa como .tabfilter…",
        _ => "Export active tab as .tabfilter…",
    }
}

/// Row label inside the `.tabfilter` picker to export all tabs into a `.tabpack`.
pub fn tabfilter_export_all_row_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Exportar todas as abas como .tabpack…",
        _ => "Export all tabs as .tabpack…",
    }
}

/// Row label inside the `.tabfilter` picker to paste from clipboard.
pub fn tabfilter_paste_row_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Colar aba da área de transferência (rgxy:// ou .tabfilter)",
        _ => "Paste tab from clipboard (rgxy:// or .tabfilter)",
    }
}

/// Row label inside the `.tabfilter` picker to copy active tab as `rgxy://` link.
pub fn tabfilter_copy_uri_row_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Copiar link rgxy:// da aba ativa",
        _ => "Copy rgxy:// link of active tab",
    }
}

/// Row label inside the `.tabfilter` picker to copy active tab as `.tabfilter` text.
pub fn tabfilter_copy_tsv_row_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Copiar configuração .tabfilter da aba ativa",
        _ => "Copy active tab as .tabfilter text",
    }
}

/// Row label inside the `.tabfilter` picker to open the local preset library folder.
pub fn tabfilter_open_folder_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Abrir pasta da biblioteca (tabfilters/)",
        _ => "Open library folder (tabfilters/)",
    }
}

pub fn tabpack_exported_notice(lang: Lang, count: usize, path: &str) -> alloc::string::String {
    match lang {
        Lang::Portuguese => alloc::format!("{count} abas exportadas: {path}"),
        _ => alloc::format!("Exported {count} tabs: {path}"),
    }
}

pub fn tabpack_batch_alert(
    lang: Lang,
    total: usize,
    new_count: usize,
    dup_count: usize,
) -> alloc::string::String {
    match lang {
        Lang::Portuguese => alloc::format!(
            "Pacote com {total} abas: {new_count} novas, {dup_count} já existem — escolha como importar"
        ),
        _ => alloc::format!(
            "Pack with {total} tabs: {new_count} new, {dup_count} already exist — choose import mode"
        ),
    }
}

/// Batch choice: add only non-colliding new tabs.
pub fn tabpack_choice_new_only(lang: Lang, count: usize) -> alloc::string::String {
    match lang {
        Lang::Portuguese => alloc::format!("Importar somente novas ({count})"),
        _ => alloc::format!("Import new only ({count})"),
    }
}

/// Batch choice: import all tabs, adding colliding ones as numbered duplicates.
pub fn tabpack_choice_all_dup(lang: Lang, count: usize) -> alloc::string::String {
    match lang {
        Lang::Portuguese => alloc::format!("Importar todas ({count}, duplicadas como (2))"),
        _ => alloc::format!("Import all ({count}, duplicate colliding as (2))"),
    }
}

/// Batch choice: replace matching existing tabs and append new ones.
pub fn tabpack_choice_replace_and_add(
    lang: Lang,
    replace_count: usize,
    new_count: usize,
) -> alloc::string::String {
    match lang {
        Lang::Portuguese => {
            alloc::format!("Substituir {replace_count} existentes e adicionar {new_count} novas")
        }
        _ => alloc::format!("Replace {replace_count} existing and add {new_count} new"),
    }
}

/// Batch choice: archive presets in `tabfilters/` without changing the active tab strip.
pub fn tabpack_choice_install_only(lang: Lang, count: usize) -> alloc::string::String {
    match lang {
        Lang::Portuguese => {
            alloc::format!("Apenas instalar {count} na biblioteca sem alterar abas")
        }
        _ => alloc::format!("Install {count} to library only (keep tabs unchanged)"),
    }
}

/// Summary notice after batch import completes.
pub fn tabpack_batch_done_notice(
    lang: Lang,
    added: usize,
    replaced: usize,
    archived: usize,
    capped: usize,
) -> alloc::string::String {
    match lang {
        Lang::Portuguese => {
            if capped > 0 {
                alloc::format!(
                    "Abas: +{added} adicionadas, {replaced} atualizadas; {archived} salvas na biblioteca ({capped} não couberam no limite de abas)"
                )
            } else if added == 0 && replaced == 0 {
                alloc::format!("{archived} presets instalados na biblioteca")
            } else {
                alloc::format!(
                    "Abas: +{added} adicionadas, {replaced} atualizadas ({archived} salvas na biblioteca)"
                )
            }
        }
        _ => {
            if capped > 0 {
                alloc::format!(
                    "Tabs: +{added} added, {replaced} replaced; {archived} saved to library ({capped} omitted due to tab limit)"
                )
            } else if added == 0 && replaced == 0 {
                alloc::format!("Installed {archived} presets to library")
            } else {
                alloc::format!(
                    "Tabs: +{added} added, {replaced} replaced ({archived} saved to library)"
                )
            }
        }
    }
}

/// Confirmation prompt when opening an external `rgxy://` link.
pub fn tabfilter_uri_confirm_alert(
    lang: Lang,
    label: &str,
    filters: &str,
) -> alloc::string::String {
    let f = if filters.trim().is_empty() {
        "*"
    } else {
        filters.trim()
    };
    match lang {
        Lang::Portuguese => {
            alloc::format!("Link rgxy:// externo: abrir aba \"{label}\" ({f})?")
        }
        _ => alloc::format!("External rgxy:// link: import tab \"{label}\" ({f})?"),
    }
}

/// Choice label to confirm applying an external `rgxy://` link or saving into library.
pub fn tabfilter_uri_choice_apply(lang: Lang, label: &str) -> alloc::string::String {
    match lang {
        Lang::Portuguese => alloc::format!("Aplicar e abrir aba \"{label}\""),
        _ => alloc::format!("Confirm and open tab \"{label}\""),
    }
}

/// Choice label to copy an `rgxy://` link or preset text.
pub fn tabfilter_copied_notice(lang: Lang, kind: &str) -> alloc::string::String {
    match lang {
        Lang::Portuguese => alloc::format!("Copiado ({kind}) para a área de transferência"),
        _ => alloc::format!("Copied ({kind}) to clipboard"),
    }
}

pub fn tabfilter_deleted_notice(lang: Lang, name: &str) -> alloc::string::String {
    match lang {
        Lang::Portuguese => alloc::format!("Preset removido da biblioteca: {name}"),
        _ => alloc::format!("Preset removed from library: {name}"),
    }
}

/// Prompt for saving or switching tab profiles.
pub fn tabprofile_save_row_label(lang: Lang, name_hint: &str) -> alloc::string::String {
    match lang {
        Lang::Portuguese => {
            if name_hint.is_empty() {
                alloc::string::String::from("Salvar conjunto atual de abas como perfil…")
            } else {
                alloc::format!("Salvar perfil atual como \"{name_hint}\"")
            }
        }
        _ => {
            if name_hint.is_empty() {
                alloc::string::String::from("Save current tab strip as profile…")
            } else {
                alloc::format!("Save current strip as profile \"{name_hint}\"")
            }
        }
    }
}

/// Confirmation after saving a tab profile.
pub fn tabprofile_saved_notice(lang: Lang, name: &str, count: usize) -> alloc::string::String {
    match lang {
        Lang::Portuguese => alloc::format!("Perfil salvo ({count} abas): {name}"),
        _ => alloc::format!("Profile saved ({count} tabs): {name}"),
    }
}

/// Confirmation after switching to a tab profile.
pub fn tabprofile_loaded_notice(lang: Lang, name: &str, count: usize) -> alloc::string::String {
    match lang {
        Lang::Portuguese => alloc::format!("Perfil ativado: {name} ({count} abas)"),
        _ => alloc::format!("Profile activated: {name} ({count} tabs)"),
    }
}

/// Row label to load all `.rgy/tabs/*.tabfilter` project tabs at once.
pub fn project_tabs_load_all_label(lang: Lang, count: usize) -> alloc::string::String {
    match lang {
        Lang::Portuguese => alloc::format!("Carregar todas as abas do projeto ({count})"),
        _ => alloc::format!("Load all project tabs ({count})"),
    }
}

/// Row label to save the active tab into `.rgy/tabs/` in the current project.
pub fn project_tabs_export_row_label(lang: Lang, project_dir: &str) -> alloc::string::String {
    match lang {
        Lang::Portuguese => alloc::format!("Salvar aba ativa em {project_dir}"),
        _ => alloc::format!("Save active tab to {project_dir}"),
    }
}

/// Status notice when no `.rgy/tabs/*.tabfilter` presets were found.
pub fn project_tabs_empty_notice(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "Nenhum preset .rgy/tabs encontrado para esta pasta/raiz",
        _ => "No .rgy/tabs presets found for this folder/root",
    }
}

/// Non-blocking warning appended when `settings.json` overrides tab keys.
pub fn tabfilter_settings_json_override_warning(lang: Lang) -> &'static str {
    match lang {
        Lang::Portuguese => "settings.json sobrescreve abas (tab.*)",
        _ => "settings.json overrides tab keys (tab.*)",
    }
}

/// Non-blocking warning suffix when an imported directory path does not exist locally.
pub fn tabfilter_missing_dir_warning(lang: Lang, dir: &str) -> alloc::string::String {
    match lang {
        Lang::Portuguese => alloc::format!("pasta inexistente: {dir}"),
        _ => alloc::format!("folder not found: {dir}"),
    }
}

/// Live match count badge inside `NewTab` / `.tabfilter` preview.
pub fn tabfilter_live_preview_count(lang: Lang, count: usize) -> alloc::string::String {
    match lang {
        Lang::Portuguese => alloc::format!("~{count} resultados"),
        _ => alloc::format!("~{count} matches"),
    }
}

/// Tooltip label for `Ctrl+Alt` + hover quick-action pills (`0` = `+`, `1` = `SET`, `2` = mode).
pub fn quick_pill_tooltip(kind: u8, lang: Lang) -> &'static str {
    match (kind, lang) {
        (0, Lang::Portuguese) => "Nova aba",
        (0, _) => "New tab",
        (1, Lang::Portuguese) => "Configurações",
        (1, _) => "Settings",
        (_, Lang::Portuguese) => "Alternar modo",
        (_, _) => "Cycle mode",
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

    /// X1: shared count sentence rule (searching, miss, full, capped).
    #[test]
    fn the_count_sentence_is_the_same_rule_on_both_faces() {
        let en = Lang::English;
        assert_eq!(
            answer_count_sentence(0, 50, false, "zebra", en),
            "no results for “zebra”"
        );
        assert_eq!(answer_count_sentence(3, 50, false, "q", en), "3 results");
        assert_eq!(answer_count_sentence(1, 50, false, "q", en), "1 result");
        assert_eq!(
            answer_count_sentence(50, 50, false, "q", en),
            "50 shown · there are more"
        );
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
        // Complement compile-time field presence by rejecting empty strings.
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
        assert_eq!(english.settings_index_sync, "sync the index now");
        assert_eq!(portuguese.settings_index_sync, "sincronizar o índice agora");
        assert!(english.index_synced.contains("{}"));
        assert!(portuguese.index_synced.contains("{}"));
        assert!(english.index_sync_failed.contains("{}"));
        assert!(portuguese.index_sync_failed.contains("{}"));
        assert_ne!(english.index_sync_none, english.index_synced);
        assert!(!english.index_sync_refused.is_empty());
        assert!(!portuguese.index_sync_refused.is_empty());
        assert_eq!(english.index_file_one, "{} file");
        assert_eq!(english.index_files_many, "{} files");
        assert_eq!(portuguese.index_file_one, "{} ficheiro");
        assert_eq!(portuguese.index_files_many, "{} ficheiros");
        assert!(english.index_deleted.contains("{}"));
        assert!(english.index_delete_failed.contains("{}"));
        assert!(portuguese.index_delete_failed.contains("{}"));
        assert_ne!(english.index_deleted_nothing, english.index_none);
    }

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
        assert!(english.settings_exported.contains("{path}"));
        assert!(portuguese.settings_exported.contains("{path}"));
        assert!(english.settings_imported.contains("replaced"));
        assert!(english.settings_imported.contains("{path}"));
        assert!(portuguese.settings_imported.contains("substituíram"));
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
        assert_eq!(english.star_one, "1 star");
        assert_eq!(portuguese.star_one, "1 estrela");
        assert_eq!(english.star_many, "{} stars");
        assert_eq!(portuguese.star_many, "{} estrelas");
    }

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
        assert_eq!(english.settings_key_star, "star");
        assert_eq!(portuguese.settings_key_star, "estrela");
        assert!(!english.help_star.is_empty());
        assert_ne!(english.help_star, portuguese.help_star);
        assert_eq!(english.notice_starred, "starred: {path}");
        assert_eq!(portuguese.notice_starred, "com estrela: {path}");
        assert_eq!(english.notice_unstarred, "the star was taken away: {path}");
        assert_eq!(portuguese.notice_unstarred, "a estrela foi tirada: {path}");
    }

    #[test]
    fn the_fast_scroll_row_has_its_words_in_both_languages() {
        let english = Text::for_lang(Lang::English);
        let portuguese = Text::for_lang(Lang::Portuguese);
        assert_eq!(english.settings_scroll_fast, "fast scroll");
        assert_eq!(portuguese.settings_scroll_fast, "scroll rápido");
    }

    #[test]
    fn the_two_languages_are_not_the_same_table() {
        assert_ne!(Text::ENGLISH.open, Text::PORTUGUESE.open);
        assert_ne!(Text::ENGLISH.placeholder, Text::PORTUGUESE.placeholder);
        assert_eq!(Text::ENGLISH.rgx, Text::PORTUGUESE.rgx);
    }

    #[test]
    fn the_brand_says_the_name_of_the_program_that_shows_the_interface() {
        assert_eq!(Brand::Launcher.word(Text::for_lang(Lang::English)), "rgxy");
        assert_eq!(Brand::Index.word(Text::for_lang(Lang::English)), "zen-rs");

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

    /// Portuguese inflects singular/plural for capped-list counts.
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

    /// Guard against unused keys; needles are split so `include_str!("text.rs")` does not self-match.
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
