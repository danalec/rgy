// SPDX-License-Identifier: Apache-2.0

//! The help text, in the languages the launcher speaks.
//!
//! The help is the program's own description of itself, and the user reads
//! it in the language the user reads: a help in the wrong language is not
//! a help, it is a wall.
//!
//! The text is a literal and not a template of many pieces: it is read top
//! to bottom as one thing, and the pieces would only hide where the
//! paragraph breaks are. The version is the one hole in it.
//!
//! Every line of the literal ends with a continuation. A line that does
//! not is a line the compiler keeps as it is — with the source's own
//! indentation in the middle of a paragraph — and the help then shows the
//! program how it is written instead of what it says.

use rgy_launcher::text::Lang;

/// The help text.
pub fn text(lang: Lang) -> String {
    match lang {
        Lang::Portuguese => portuguese(),
        _ => english(),
    }
}

/// The help, in English.
fn english() -> String {
    format!(
        "rgxy {version} — the launcher of the rgy daemon: a floating window on Windows, Linux and FreeBSD, a terminal interface elsewhere.\n\
         \n\
         usage:\n  \
           rgxy                    # the resident launcher: the window on Windows, Linux and FreeBSD; the terminal interface on macOS\n  \
           rgxy [--tui] [--query <text>] [--limit <n>] [--endpoint <e>] [--no-hook] [--show] [--toggle]\n  \
                [--theme <name>] [--pick] [--fzf-binary <p>] [--fzf-arg <arg>]\n\
         \n\
         options:\n  \
           --tui              the terminal interface (an alternative on Windows, Linux and FreeBSD; the launcher on macOS)\n  \
           --query <text>     one search: prints the paths and leaves\n  \
           --limit <n>        how many results (default: 50; capped at 100 000)\n  \
           --endpoint <e>     pipe:<name> | uds:<path> | stdio\n  \
           --no-hook          does not install the global shortcut\n  \
           --show             opens the window right away\n  \
           --toggle           toggles the running launcher open/closed (or starts & opens)\n  \
           --theme <name>     use \"auto\", a built-in theme, or a custom JSON theme without saving\n  \
           --smoke            opens it, says how long it took, and leaves\n  \
           --json             one object a line: path, span, line, context\n  \
           --pick             hands the results to a picker and prints the choice\n  \
           --fzf-binary <p>   the picker to run (default: fzf or sk on the PATH)\n  \
           --fzf-arg <arg>    one argument for the picker, repeatable\n  \
           --import-tab <p>   import a .tabfilter/.tabpack or rgxy:// URI (repeatable, or positional)\n  \
           --import-tab-dir <d> import every .tabfilter/.tabpack in a folder\n  \
           --export-tab <t>   export tab (1-based index, label, or 'active') to .tabfilter\n  \
           --export-all-tabs  export the entire tab strip to a .tabpack bundle (--output <p>)\n  \
           --tab-profile <n>  activate a named tab strip profile (from tabfilters/profiles/)\n  \
           --export-profile <n> export active tabs as named profile <n> in tabfilters/profiles/\n  \
           --project-tabs     import .rgy/tabs/*.tabfilter presets from current workspace\n  \
           --output <p>       output file path for --export-tab / --export-all-tabs\n  \
           --allow-duplicate  allow adding duplicate tab without prompting (--no-gui)\n  \
           --replace-duplicate replace colliding tab without prompting (--no-gui)\n  \
           --no-gui           run tab import/profile commands headlessly without GUI\n  \
           --register-file-assoc   associate .tabfilter, .tabpack, and rgxy:// links with rgxy\n  \
           --unregister-file-assoc remove user .tabfilter/.tabpack/rgxy:// OS associations\n  \
           --doctor           where the stores live, and whether they read\n  \
           -h, --help         this text\n  \
           -V, --version      the version\n\
         \n\
         The launcher is a client: the index is in the daemon (searchd), and a\n\
         keystroke is a question sent down a pipe.\n\
         \n\
         With no daemon at all (the pipe or socket is not there), the name\n\
         search falls back to a local index of your home folder\n\
         (USERPROFILE on Windows; the current folder only when there is no\n\
         home), read from the cache or scanned once; the line under the\n\
         field says so. A daemon that is slow, refuses, or answers badly is\n\
         never replaced, and an explicit --endpoint never falls back. The\n\
         content layer (grep:) still needs the daemon.\n\
         \n\
         With --pick, the results go to a picker and the choice comes out on\n\
         stdout, one path per line — the same contract as --query.\n\
         \n\
         The paths come out one per line. A path that carries a\n\
         line break does not fit in one line: it is left out, and\n\
         rgxy says on stderr how many were left out.\n\
         \n\
         The default picker is fzf or sk: only they read the list\n\
         separated by NUL. A named picker that does not read it — peco,\n\
         fz — gets the list with one path per line.\n\
         \n\
         In the bar: = <expr> — inline calculator & unit/base converter;\n\
         file: folder: doc: pic: video: audio: star: — filters;\n\
         >open >edit >folder >terminal >copy >copy-name >copy-folder >copy-content >preview >split >mode >new-tab >edit-tab >save-tab >dup-tab >reopen-tab >pin-tab >close-other-tabs >menu >settings >stars >theme >daemon — commands;\n\
         grep: sem: (Alt+M cycles Names / Grep / Semantic / Hybrid) — content & semantic search over files. The settings\n\
         live in settings.tsv, beside the index, and >settings is the\n\
         panel that writes it. Keys set by hand in settings.json, in the\n\
         same folder, win and are read-only in the panel (including custom ~/.config/rgy/themes/*.json).\n\
         \n\
         Both faces carry out the same actions: open a result, edit in $VISUAL/$EDITOR (Ctrl+E), open its\n\
         folder, open a terminal there (Ctrl+Alt+T), copy its path/name/folder/content\n\
         (Ctrl+C / Ctrl+Alt+C / Ctrl+Shift+C / >copy-content), quick-open visible slots 1–9\n\
         (Alt+1–9), manage tabs (Ctrl+N new, Ctrl+Alt+Del close, Ctrl+Shift+T reopen, Ctrl+1–9 switch, Ctrl+Shift+PgUp/PgDn move),\n\
         preview with syntax/match highlighting & document adapters (Ctrl+P overlay, Alt+P split-pane, PgUp/PgDn),\n\
         browse directories cleanly (Tab enters, Backspace pops), multi-select items (Ctrl+Space, Shift+Up/Down for batch copy/star),\n\
         open settings (Ctrl+,), toggle interactive help (F1) and star items\n\
         (Ctrl+D). In the window Shift+Enter expands the multiline input box (input.newline,\n\
         configurable to Ctrl+Enter/Alt+Enter/Enter, while Ctrl+Enter opens the result); when the\n\
         newline is another key's, Shift+Enter opens the folder. >folder or right-clicking a row opens\n\
         the folder, and dragging a file or folder drops it into the\n\
         bar. In the terminal Ctrl+O opens, Ctrl+P previews, Alt+P splits preview, Ctrl+K opens the\n\
         actions menu, Ctrl+S edits the settings and Ctrl+V pastes (the terminal's own paste key on\n\
         POSIX); Shift+Enter (where the terminal reports it) expands the input box, or opens the folder\n\
         when the newline is another key's; Enter opens/prints the chosen path\n\
         (or Ctrl+Enter when Enter inserts newlines), and >folder opens the folder. In the window and in the terminal\n\
         Ctrl+Up and Ctrl+Down recall the queries you used before.\n\
         \n\
         exit codes: 0 = matches, 1 = no matches, 2 = error (usage or I/O).",
        version = env!("CARGO_PKG_VERSION"),
    )
}

/// The help, in Portuguese.
fn portuguese() -> String {
    format!(
        "rgxy {version} — o lançador do daemon rgy: uma janela flutuante no Windows, no Linux e no FreeBSD, uma interface de terminal nas outras plataformas.\n\
         \n\
         usage:\n  \
           rgxy                    # o lançador residente: a janela no Windows, no Linux e no FreeBSD; a interface de terminal no macOS\n  \
           rgxy [--tui] [--query <texto>] [--limit <n>] [--endpoint <e>] [--no-hook] [--show] [--toggle]\n  \
                [--theme <nome>] [--pick] [--fzf-binary <p>] [--fzf-arg <arg>]\n\
         \n\
         options:\n  \
           --tui              a interface de terminal (uma alternativa no Windows, no Linux e no FreeBSD; o lançador no macOS)\n  \
           --query <texto>    uma busca só: imprime os caminhos e sai\n  \
           --limit <n>        quantos resultados (default: 50; no máximo 100 000)\n  \
           --endpoint <e>     pipe:<nome> | uds:<caminho> | stdio\n  \
           --no-hook          não instala o atalho global\n  \
           --show             abre a janela logo de início\n  \
           --toggle           alterna a janela do lançador aberta/fechada (ou inicia aberta)\n  \
           --theme <nome>     usa \"auto\", um tema embutido ou JSON personalizado nesta sessão sem gravar\n  \
           --smoke            abre-a, diz quanto tempo levou, e sai\n  \
           --json             um objecto por linha: caminho, troços, linha, contexto\n  \
           --pick             entrega os resultados a um picker e imprime a escolha\n  \
           --fzf-binary <p>   o picker a rodar (default: fzf ou sk no PATH)\n  \
           --fzf-arg <arg>    um argumento para o picker, repetível\n  \
           --import-tab <p>   importa preset .tabfilter/.tabpack ou link rgxy:// (repetível/posicional)\n  \
           --import-tab-dir <d> importa todos os .tabfilter/.tabpack de uma pasta\n  \
           --export-tab <t>   exporta aba (índice 1-based, nome ou 'active') para .tabfilter\n  \
           --export-all-tabs  exporta todas as abas atuais para um pacote .tabpack (--output <p>)\n  \
           --tab-profile <n>  ativa um perfil salvo de abas (de tabfilters/profiles/)\n  \
           --export-profile <n> salva todas as abas atuais como perfil nomeado <n>\n  \
           --project-tabs     importa presets .rgy/tabs/*.tabfilter do projeto atual\n  \
           --output <p>       caminho de saída para --export-tab / --export-all-tabs\n  \
           --allow-duplicate  permite adicionar aba duplicada sem perguntar (--no-gui)\n  \
           --replace-duplicate substitui aba existente sem perguntar (--no-gui)\n  \
           --no-gui           executa importação/perfil sem abrir a janela\n  \
           --register-file-assoc   associa .tabfilter, .tabpack e links rgxy:// ao rgxy\n  \
           --unregister-file-assoc remove associações .tabfilter/.tabpack/rgxy:// deste usuário\n  \
           --doctor           onde vive cada ficheiro de estado, e se lê\n  \
           -h, --help         este texto\n  \
           -V, --version      a versão\n\
         \n\
         O lançador é um cliente: o índice está no daemon (searchd), e uma\n\
         tecla é uma pergunta enviada por um pipe.\n\
         \n\
         Sem daemon nenhum (o pipe ou o socket não existe), a busca de nomes\n\
         recorre a um índice local da sua pasta pessoal (USERPROFILE no\n\
         Windows; a pasta atual só quando não há pasta pessoal), lido da\n\
         cache ou varrido uma vez; a linha sob o campo diz isso. Um daemon\n\
         lento, que recusa ou que responde mal nunca é substituído, e um\n\
         --endpoint explícito nunca recorre ao índice local. A camada de\n\
         conteúdo (grep:) continua a precisar do daemon.\n\
         \n\
         Com --pick, os resultados vão para um picker e a escolha sai na\n\
         stdout, um caminho por linha — o mesmo contrato de --query.\n\
         \n\
         Os caminhos saem um por linha. Um caminho que carregue uma\n\
         quebra de linha não cabe numa linha: ele fica de fora, e o\n\
         rgxy diz no stderr quantos ficaram.\n\
         \n\
         O picker por omissão é o fzf ou o sk: só eles leem a lista\n\
         separada por NUL. Um picker nomeado que não a leia — o peco, o\n\
         fz — recebe a lista com um caminho por linha.\n\
         \n\
         Na barra: = <expr> — calculadora e conversor inline;\n\
         file: folder: doc: pic: video: audio: star: — filtros;\n\
         >open >edit >folder >terminal >copy >copy-name >copy-folder >copy-content >preview >split >mode >new-tab >edit-tab >save-tab >dup-tab >reopen-tab >pin-tab >close-other-tabs >menu >settings >stars >theme >daemon — comandos;\n\
         grep: sem: (Alt+M alterna Nomes / Grep / Semântico / Híbrido) — conteúdo e busca semântica nos ficheiros. As\n\
         configurações vivem em settings.tsv, ao lado do índice, e\n\
         >settings é o painel que o escreve. As chaves definidas à mão\n\
         em settings.json, na mesma pasta, prevalecem e o painel não as\n\
         altera (incluindo temas personalizados ~/.config/rgy/themes/*.json).\n\
         \n\
         As duas faces executam as mesmas ações: abrir um resultado, editar no $VISUAL/$EDITOR (Ctrl+E), abrir\n\
         a sua pasta, abrir um terminal lá (Ctrl+Alt+T), copiar caminho/nome/pasta/conteúdo\n\
         (Ctrl+C / Ctrl+Alt+C / Ctrl+Shift+C / >copy-content), abrir rapidamente os slots 1–9\n\
         (Alt+1–9), gerir abas (Ctrl+N nova, Ctrl+Alt+Del fechar, Ctrl+Shift+T reabrir, Ctrl+1–9 alternar, Ctrl+Shift+PgUp/PgDn mover),\n\
         pré-visualizar com realce de sintaxe e adaptadores de documentos (Ctrl+P overlay, Alt+P dividido, PgUp/PgDn),\n\
         navegar em pastas (Tab entra, Backspace sobe), seleção múltipla (Ctrl+Space, Shift+Up/Down para copiar/favoritar em lote),\n\
         abrir as configurações (Ctrl+,), abrir a ajuda interativa (F1) e marcar favoritos\n\
         (Ctrl+D). Na janela Shift+Enter expande a caixa de busca multilinha (input.newline,\n\
         configurável para Ctrl+Enter, Alt+Enter ou Enter, enquanto Ctrl+Enter abre o resultado); quando\n\
         a nova linha é de outra tecla, Shift+Enter abre a pasta. >folder ou o botão direito num resultado\n\
         abre a pasta e arrastar um ficheiro ou pasta preenche a barra.\n\
         No terminal Ctrl+O abre, Ctrl+P pré-visualiza, Alt+P divide a pré-visualização, Ctrl+K abre o menu\n\
         de ações, Ctrl+S edita as configurações e Ctrl+V cola (a tecla de colar do próprio terminal no\n\
         POSIX); Shift+Enter (onde o terminal o reporta) expande a caixa, ou abre a pasta quando a nova\n\
         linha é de outra tecla; Enter abre/imprime o caminho escolhido (ou Ctrl+Enter quando Enter quebra\n\
         linha) e >folder abre a pasta. Na janela e no terminal Ctrl+Up e Ctrl+Down\n\
         recordam as consultas que usou antes.\n\
         \n\
         códigos de saída: 0 = resultados, 1 = sem resultados, 2 = erro (uso ou E/S).",
        version = env!("CARGO_PKG_VERSION"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A paragraph is a paragraph.
    ///
    /// A source line that does not end with a continuation ends the
    /// paragraph with a raw newline and the source's own indentation, and
    /// the help then shows the program how it is written instead of what it
    /// says. The paragraph is one line in the output, in both languages.
    #[test]
    fn a_paragraph_is_one_line_in_the_output() {
        let english = english();
        let portuguese = portuguese();
        for (lang, text) in [(Lang::English, &english), (Lang::Portuguese, &portuguese)] {
            for line in text.lines() {
                assert!(
                    !line.starts_with("         "),
                    "the help carries the source's indentation: {line:?} ({lang:?})"
                );
            }
        }
        assert!(
            english.contains(
                "The paths come out one per line. A path that carries a\n\
                 line break does not fit in one line: it is left out, and\n\
                 rgxy says on stderr how many were left out."
            ),
            "the paragraph is broken: {english}"
        );
        assert!(
            portuguese.contains(
                "Os caminhos saem um por linha. Um caminho que carregue uma\n\
                 quebra de linha não cabe numa linha: ele fica de fora, e o\n\
                 rgxy diz no stderr quantos ficaram."
            ),
            "the paragraph is broken: {portuguese}"
        );
    }

    /// The help says what a bare `rgxy` does.
    ///
    /// The usage text is the program's own description of itself, and a
    /// line that does not say that the launcher is the launcher is a line
    /// that leaves the reader guessing.
    #[test]
    fn the_help_says_that_a_bare_rgxy_is_the_launcher() {
        let english = english();
        let portuguese = portuguese();
        assert!(english.contains("the resident launcher"), "{english}");
        assert!(portuguese.contains("o lançador residente"), "{portuguese}");
    }

    /// The help offers only the pickers that can read the list.
    ///
    /// The default is the picker that reads the NUL-separated list: `peco`
    /// and `fz` do not, and offering them is offering a picker that never
    /// sees the results.
    #[test]
    fn the_help_offers_only_the_pickers_that_can_read_the_list() {
        let english = english();
        let portuguese = portuguese();
        assert!(
            english.contains("default: fzf or sk on the PATH"),
            "{english}"
        );
        assert!(
            !english.contains("default: peco"),
            "the default is not a picker that cannot read the list: {english}"
        );
        assert!(
            portuguese.contains("default: fzf ou sk no PATH"),
            "{portuguese}"
        );
    }

    /// Help documents Shift+Enter expanding the multiline box and Ctrl+Enter opening results.
    #[test]
    fn the_help_says_shift_enter_expands_and_ctrl_enter_opens() {
        let english = english();
        let portuguese = portuguese();
        assert!(
            english.contains("Shift+Enter expands the multiline input box"),
            "{english}"
        );
        assert!(english.contains("Ctrl+Enter opens the result"), "{english}");
        assert!(
            portuguese.contains("Shift+Enter expande a caixa de busca multilinha"),
            "{portuguese}"
        );
        assert!(
            portuguese.contains("Ctrl+Enter abre o resultado"),
            "{portuguese}"
        );
    }

    /// The help says the history is the terminal's too.
    ///
    /// The window and the terminal walk the same queries with the same
    /// keys, and a help that sends the user to the window for a key the
    /// terminal also answers to is a help about half the product.
    #[test]
    fn the_help_says_the_terminal_recalls_the_queries_too() {
        let english = english();
        let portuguese = portuguese();
        assert!(
            english.contains("In the window and in the terminal"),
            "{english}"
        );
        assert!(
            english.contains("Ctrl+Up and Ctrl+Down recall the queries you used before."),
            "{english}"
        );
        assert!(
            portuguese.contains("Na janela e no terminal"),
            "{portuguese}"
        );
        assert!(
            portuguese.contains("Ctrl+Up e Ctrl+Down\nrecordam as consultas que usou antes."),
            "{portuguese}"
        );
    }

    /// The help names the flags the command line has.
    #[test]
    fn the_help_names_the_picker_flags() {
        let english = english();
        let portuguese = portuguese();
        for needle in ["--pick", "--fzf-binary", "--fzf-arg"] {
            assert!(
                english.contains(needle),
                "the help needs `{needle}`: {english}"
            );
            assert!(
                portuguese.contains(needle),
                "the help needs `{needle}`: {portuguese}"
            );
        }
    }
}
