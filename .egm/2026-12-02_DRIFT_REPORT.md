# EGM drift report — 2026-12-02 (the terminal's field, the terminal's history)

Direction: both. The pass began as a hunt for room for improvement in
`rgxy` and in the terminal interface, and it found two things the code
contradicts, one thing the code never did, and three documents that had
drifted behind the code. The contracts that describe the touched code are
corrected here and in the tree; the documents are corrected where they live
(`MANUAL.md`, `docs/tui.md`, `bins/rgxy/src/usage.rs`), and the durable
notes carry the conclusions.

This is a **scoped** pass: it covers the contracts of the code the change
touched — `crates/launcher`, `bins/search-ui` and `bins/rgxy` — and the
documents that describe them. The full fresh-context review of every
tracked contract is the [2026-11-07 report](./2026-11-07_DRIFT_REPORT.md)
and it still stands for the contracts this pass did not touch.

`DRIFT_STATUS.md` names this report; `unresolved: 0` means no drift finding
and no verification gap is outstanding.

## 1. The field took the bytes of a paste as they were

**Found, measured, and fixed.** The terminal's field is one line and the
frame is painted one row at a time (`bins/search-ui/src/ui.rs`,
`App::draw` → `App::write_line` → `term::Screen::print`). The bytes of a
bracketed paste arrive as one `KeyCode::Char` each (`term.rs`,
`Decoder::decode`), and the field took them as they were
(`App::insert`). A pasted line break therefore went into the field and into
the frame, and a pasted escape went into the frame as the terminal's own.

Measured against the tree before the change, with the real decoder and the
real painter (`ui.rs`, probe over `term::Decoder` → `App::handle_key` →
`App::draw`):

- a paste of `one\ntwo` left the field holding `"one\ntwo"` and **the frame
  carried the `\n`** — the rest of the prompt row would be painted on the
  row below;
- a paste of `\e[2Jinvoice` left the field holding `"\u{1b}[2Jinvoice"` and
  **the frame carried the `\e[2J`** — the terminal would have cleared the
  screen the user is looking at.

The rule is now the model's own (`crates/launcher/src/query.rs`,
`field_char` and `one_line`): a character that the terminal reads as
something other than text is not in the field; it is the separator between
two words — a space when there is text before it, nothing when there is
not. The set of characters is the one the shared history already used
(`rgy_launcher::queries::Queries::keeps` refuses a query with a control
character in it), so the field and the history now agree.

Both faces hold the field to it: the window through the shared model
(`Query::insert`, `Query::insert_str`) and the terminal through
`field_char` in its own field (`rgy_search-ui`'s `App::insert`). Before the
change only the terminal held it, and the window's paste still reached the
daemon as a query the field did not show.

## 2. The terminal did not answer to the keys it showed

**Found and closed.** The launcher's key map carries two bindings for the
queries the user used before (`crates/launcher/src/bindings.rs`,
`Shortcut::CtrlUp` → `Binding::HistoryOlder`, `Shortcut::CtrlDown` →
`Binding::HistoryNewer`). The terminal's settings panel lists those two
rows as rows of its own map, and its own code refused to bind them:

> the history is the window's: the terminal has none, does not answer to
> those keys today and must not start

The model had the whole walk (`rgy_launcher::queries::Queries`), the file
had the whole store (`bins/rgxy/src/queries.rs`), and the terminal's help
pointed at the window for the keys. The terminal now walks the history the
way the window does: the field is filled with the query and the question is
asked again, a recall that does not change the field asks nothing, and past
the newest the field is what the user was typing when the walk began.

The store is read once, before the alternate screen is up — a word about a
file that could not be read belongs on the terminal and not on the frame —
and the writes go to a thread of their own (`bins/rgxy/src/tui_actions.rs`,
`Writer`), because the store is behind a lock that can be held for seconds
and the terminal cannot wait for it with the frame on the screen. The
runner waits for that thread when it is dropped, after the screen is down,
and says there what the write could not do.

## 3. The copy said more than the terminal could know

**Found and closed.** The terminal's `>copy` writes OSC 52 — the escape
sequence a terminal understands — to `/dev/tty`, and the notice said "copied
{} to the clipboard". The Win32 clipboard on Windows really has the path
after the call; a terminal that does not implement OSC 52 ignores the
bytes, and the notice claimed a clipboard that was never touched.

The sentence is the machine's now: `Runner::copy_path` answers with the
word the interface shows, and the machine picks it — the Win32 clipboard
says "copied {} to the clipboard" because it can say so, and the terminal
says "wrote {} to the terminal's clipboard" because what it did was write
to the terminal's clipboard. A face that cannot carry an action out must
not claim it did.

The vocabulary grew the word (`notice_copied_terminal`, in both languages),
and a test holds the rule: a machine that asks for the terminal's word
gets the terminal's word in the notice, and not the window's.

## 4. A panic in the console's second half

**Found and closed.** `term.rs`'s Windows path made a character out of two
surrogate halves with `decode_utf16(..).next().unwrap()`. The console's
second half may be anything at all — a key that is not a half, a release,
another kind of record — and a pair that is not a pair is not a character.
The answer is `None`, and `None` is not a panic in the read loop.

## 5. The two panels were two lists

**Found and closed.** The settings panel is the map of one file that both
faces read, and both faces said so — in the contracts, in the manual and
in the code. The rows themselves were two hand-kept lists: the window's
`SETTINGS` in `bins/rgxy/src/gui.rs` and the terminal's `enum Setting` and
`SETTINGS` in `bins/search-ui/src/ui.rs`, both private, with nothing
comparing them.

They had already drifted: the window's panel grew a zoom row (the user's
zoom, `overlay.zoom`) and the terminal's did not, so the zoom was a
setting the user could reach from one face and not from the other — and
the terminal's panel was the map of a file it was missing a row of.

The list is one list now: `rgy_launcher::SETTINGS` and
`rgy_launcher::Setting` live in the model, and both faces draw it. The
compiler is the guard: a row added to the list that a face does not
handle does not compile, so the drift that a test would have to look for
is now a build error. The terminal's panel carries the zoom, and the
zoom row writes the window's setting — the terminal has no picture to
draw at it, and the window is the one that does.

A test in the model holds the list to the file: the rows are the keys of
`settings.tsv` in the order the panel shows them, the shortcut rows are
the model's own actions in the model's order, and the panel is twelve
settings, nine shortcuts and the way back.

## 6. The row cut its name two ways

**Found and closed.** The row of the results is the name and the folder
that holds it, and the name is cut when it does not fit. The terminal
cut it in **characters** while the terminal's budget is **cells** — the
rule the tree states everywhere else ("the width is in cells and not in
characters"). A name with a CJK ideograph lost its head: the room
counted four characters where the name took six cells, and the row said
`…t` where the name was `一文.txt`.

And the cut was not one cut: a name the query did not match was cut at
its **end** (`…_name_that_does_not_fit.txt`) and a name the query did
match was cut at its **start** (`a_very_long_file_name_that_d`) — the
same name, two different cuts, and the row jumped about as the user
typed.

Both are the model's rule now (`rgy_launcher::elide`): a name that does
not fit is cut in the **middle**, the end of the name kept whole — the
way the window cuts it — and the room is measured in cells. The matched
characters are the model's runs, so the two faces cut a name the same
way and mark it the same way. The parent's room is what is left of the
row.

## 7. The frame painted what the terminal read for itself

**Found and closed.** The names come from the disk, the preview's lines
come from a file, and the settings' values come from a file a person
edited by hand. The terminal reads an escape in them as an escape, and
the frame wrote them as they were. Measured against the tree before the
change, with the real painter: a row whose name was
`evil␛[2J.txt` put the `␛[2J` in the frame, and a preview of a file
that said `before␛[2Jafter` put it in the frame too — the terminal
would have cleared the screen the user was looking at, and a preview of
a file with colours in it ran them.

The text that is painted is now the text that may be shown
(`term::safe_text`): a character that is not text is a space — the
field's own rule — and a whole escape sequence goes, so that none of it
is left on the screen as text. It is applied where the text enters the
frame: the row's name and folder, the notice's title and lines (the
preview's own lines and the paths), the settings' values and the
header's root.

Two things are worth saying plainly:

- The marks the query left stay on the characters the engine matched:
  the runs are computed on the raw name and the escape is dropped from
  the painted piece, so the escape does not move the mark onto another
  character.
- The path the terminal prints when a result is chosen is **data**, not
  a picture: it goes to the next program in the pipe, exactly as it is,
  and a pipe that gets a different path is a pipe that breaks what it
  was given.

The limit is the one a terminal's own reader has: the sequence dropped
is the one that starts with `ESC [` and ends with its final byte, and a
sequence that a piece boundary breaks in two loses only the half in each
piece — the rest is shown, never run.

## 8. The panel said a position it was not at

**Found and closed.** The window's position is in thousandths — five
hundred is the middle of the work area — and the panel showed it as
`overlay.x / 10`, a percent cut in whole: a position of 25 thousandths
is two and a half per cent, and the panel said "2%". The step is 25
thousandths, so half the steps the user takes land on a number the
panel rounds away.

The number is the model's now (`rgy_launcher::percent_of`), and both
faces use it: "2.5%" in English and "2,5%" in Portuguese, the separator
being the language's the other way round from the thousands separator.
The window and the terminal said the same wrong number before, and they
say the same right number now.

## 9. One count, two spellings

**Found and closed.** The terminal's header grouped the count of the index
in threes — "5,151,234" — and the window's line wrote the count of the
answer raw: "5151234 results". The same number, two spellings, and a
number spelled the other way round is a number the reader has to read
twice.

The rule is the model's now (`rgy_launcher::thousands`): the digits in
threes, with the separator the language reads — a comma in English and a
dot in Portuguese — and both faces use it. The helper the terminal kept
for itself moved to the model with its test, and the window's line says
what the terminal's header says.

## 10. The code said what the code no longer did

**Found and closed.** The pass left words behind that the code had
outgrown, and a reader would have believed them:

- the terminal's `>daemon` said "the terminal has no machine behind it"
  — it has one (the seam carries the window's own actions); what it does
  not have is a way to start a daemon, so it names the command instead;
- the terminal's settings panel said it was "the terminal's copy of the
  GUI's `settings_rows`, and the GUI's list is the authority" — the list
  is the model's now, and neither face is a copy of the other;
- the two contracts repeated the first claim, and the launcher's own
  contract said of the daemon action that "the terminal has no machine
  behind it".

The house's rule is that the code says what it does: a comment that
describes a tree that is not there is a lie a reader cannot check.

## 11. The terminal did not say what the answer was

**Found and closed.** The window's line under the field says how many
results the question had and which layer answered it ("12 results · names
· rgx"). The terminal's footer said neither: it carried a prose about the
search — "every keystroke is a whole-disk search" — which is not true of
a content search with a names filter (the scope is the files the names
chose) and says nothing about how many results there were. The header
carries the size of the *index*, which is a different number: the user
was told how big the tree is and not how many answers their question
had.

The answer comes from the answer. The daemon says which layer answered
and the client already carried it in its status — the terminal could not
ask, because the shape it has (`rgy_launcher::Source`) had no way to say
it. The trait now has one (`Source::layer`, `None` by default, the way
`indexed` is), the client's daemon source answers it, and the terminal's
footer says the count and the layer in the words the window uses.

Two rules about the room came with it: the count is the truth about the
question and it survives a narrow terminal, while the chart is the
history of it and goes first; and the browse view has no count to say —
the header carries the size of the index — so its label is the prose, and
the prose is the first thing to go, as it was.

## 12. The legend did not list the keys

**Found and closed.** `Ctrl+K` with no result selected is the terminal's
legend, and the document promised that "the keys are always
discoverable" there. It listed the commands and nothing else: the keys
the field answers to — the ones the user bound, the ones the platform
owns, the way out — were only to be found in the settings panel, and the
history keys (the ones this pass had just given the terminal) were
nowhere in the interface.

The legend lists them now: the commands with the key that does each one,
and the field's own keys with the words the model owns. The window's help
panel takes the same words from the same place (`rgy_launcher::text::help_word`),
so the two faces show one map — a key that says one thing in one face and
another in the other is a key the user has to learn twice.

The passage also removed a word the product no longer says (`notice_actions`,
the legend's old title) and fixed a stale layer: the in-process search
answered in the name layer by inheriting the browse view's value, and the
layer is the answer's.

## 13. The terminal did not say what the daemon had said

**Found and closed.** The daemon's warnings are its own words — the answer
stops at the limit, the content layer could not read a file — and the
window says them in the line under the field. The terminal's footer did
not, and its own comment said why: "the daemon's own words … would need a
`warnings` accessor on the `Source` trait, which is not this file". The
comment was a description of the gap, written as if the gap were a fact of
the tree.

The accessor is there now (`Source::warnings`, empty by default, the way
`indexed` and `layer` are), the daemon's source answers from the same
status the window reads, and the footer says the words the way the
window's line joins its parts — after the count, with the daemon's
absence, and before the chart: the truth about the answer survives a
narrow terminal, the history of it does not.

## 14. Documents that had drifted

- `docs/tui.md` said the settings panel has "the same twelve rows as the
  window's panel". The panel has the window's thirteen rows **and nine more**
  — one per bindable action — and the capture (the panel waiting for the
  key that will do the thing) was not described at all. The document now
  describes the twenty-two rows, the capture, the history keys and the
  field's rule. (The count was measured: the model's list
  (`rgy_launcher::SETTINGS`) holds twenty-two rows — thirteen settings and
  the nine keys the user can bind.)
- `MANUAL.md` and `bins/rgxy/src/usage.rs` said the history was the
  window's. Both faces walk it now, with the same keys, and the help says
  so in both languages.
- `bins/rgxy/src/main.rs` said of the query store that "only the window
  records and recalls them" and silenced `dead_code` for the hosts with no
  window. The terminal reads and writes that store on every host, and the
  target check for `x86_64-apple-darwin` confirms the silence is no longer
  needed.

## 15. The contracts this pass touched

- `crates/launcher/src/EGM.md` — the new surface (`query::field_char`,
  `query::one_line`, the panel's `Setting`/`SETTINGS`, `percent_of`,
  `text::thousands`, `Source::layer`, `Source::backend`,
  `Source::pack_store` and `text::help_word`) and the rules, in the
  interface list and in the invariants; and the claim about the daemon
  action that the terminal has no machine, corrected.
- `bins/search-ui/src/EGM.md` — the seam (`Runner::queries`,
  `Runner::save_queries`, and `copy_path`'s sentence), the field's rule,
  the history's walk, the panel's one list, the row's cut by the model's
  rule, the text the terminal may be shown (`term::safe_text`), the
  `Decoder` invariant read together with the field's rule (the decoder
  says the byte is a character; the field says what it does with it), the
  footer's facts (the count, the layer, the backend, the mark) and the
  count's survival of a narrow terminal, and the same claim about the
  daemon, corrected.
- `bins/rgxy/src/EGM.md` — the machine behind the terminal's actions: the
  store it reads, the thread it writes on, the sentence it asks for, the
  word it says when the session ends, the one list both panels draw, and
  the two facts the answer carries about itself (which machine answered,
  and whether the daemon behind it has a pack store).

`.egm/CONTRACTS.index` was regenerated with `check-egm-contracts -Fix`
after the edits, and the checker passes over all 58 contracts.

## 16. The terminal did not say which machine answered

**Found, measured, and fixed.** The window's line under the field names the
content layer's backend and the daemon's pack store (`bins/rgxy/src/gui.rs`,
`status_line`): "12 results · content · adapters · TV". The terminal's
footer — the same line in the other face — named neither, and could not:
the `Source` trait had no accessor for either fact
(`crates/launcher/src/source.rs`), so the terminal had nothing to ask the
daemon with.

Measured before the change, with the real footer over the terminal's own
test double (the `Recorder` the `search-ui` crate's tests use): the
footer's text for a content answer was `0 results · content · no connection
to the daemon` — the count, the layer, the daemon's absence, and nothing
about the machine that answered. The window's line said `3 results ·
content · rgx` for the same answer. The source that carries the facts to
the terminal is the real one, and the tests below are the ones that say so:
the daemon's own `DaemonSource` against a daemon that says `"tv":true`.

The two facts travel the way the layer and the warnings travel: as
accessors of the `Source` trait (`Source::backend`, `Source::pack_store`),
so the daemon says them and the terminal asks for them. The backend is the
**answer's**: the daemon's answers are the adapters' answers and the
fallback's are the binary's, and deciding it from "is the daemon up" would
say "adaptadores" for an answer the `rgx` binary produced while the daemon
was away. The mark is the **daemon's own** fact — the daemon says it has a
pack store (`--tv-dir`) in its status, and a daemon with a store answers
the content layer from it, because the store searches the corpus whole and
the scope filters what it found — and it belongs to the answer: an answer
the `rgx` binary produced, an answer from the names and an answer that was
cleared all carry no mark, and a mark left over from the daemon's own
answer would be a mark about an answer nobody got.

The `Status` carries the backend as the model's `ContentBackend` and not as
a word: the word is the model's (`tools.rs::ContentBackend`, `label`), said
in the language the user reads. The two faces speak one language — the
window's is the source's (`gui.rs`, `let lang = source.lang();`) and the
terminal's is the same `lang` the source was built with (`main.rs`,
`run_with_source_lang_theme_and_runner`).

Measured and closed by four tests: the footer's text before and after
(above), the window's line (`the_line_says_the_daemons_pack_store`), the
daemon's own source against a daemon that says `"tv":true`
(`the_daemons_pack_store_reaches_the_answer`), the same without an
explicit connect, because the terminal's first question is the first
contact (`the_pack_store_is_learned_by_the_first_question`), and the
fallback that must not leave the mark behind
(`a_failed_fallback_does_not_leave_the_last_answers_status`).

The chain that carries the facts to the window's line is the daemon's own
status, brought over whole: the source sets them when it answers, the
clock's question brings the status as a snapshot (`daemon.rs`, the source's
`snapshot`), and the line reads it. A name answer, an answer the `rgx`
binary produced and an answer that was cleared all carry neither fact, and
the source says so with them gone
(`a_name_answer_carries_no_backend_and_no_mark`, in the daemon's own
source).

## 17. The count could vanish from a narrow terminal

**Found, measured, and fixed.** The footer's budget is a fight between the
count, the chart and the percentiles, and the count lost it: the label was
drawn only when it fitted **beside** the statistics
(`bins/search-ui/src/ui.rs`, `App::footer_line`). The label is the count and
the layer — `1 results · names`, seventeen columns, measured — and the
statistics carry the times the machine took, and their width is the width
of those times: "first 4 µs  p50 117 µs  p90 117 µs" is thirty-four columns
and "first 1200.0 ms  p50 12000.0 ms  p90 12000.0 ms" is forty-seven. The
two do not fit in fifty, and the count was the one that went: the count is
the truth about the question, the percentiles are the history of it, and the
history was kept while the truth was dropped.

Measured on this host with the real footer, at fifty columns: the footer's
text was `           █  first 4 µs  p50 117 µs  p90 117 µs  ` — the chart,
the percentiles, and no count at all. The label (`N results · names`) is
seventeen columns and the statistics thirty-four, and fifty is not enough
for the two: the count was the thing that went. The width of the
statistics is the width of the times they carry, so a slow machine's
statistics are wider still and the count is gone there too, and a fast
machine with a short label still fits it. The count's place in the footer
must not depend on either.

The fix is the order the contract already says: the count keeps its place,
the chart goes first, and the percentiles go with it when they do not fit
beside the count. The browse view does not change — the label is the prose
there, and the prose is the first thing to go. The two spaces between the
label and the statistics are now counted in the room they take, which they
were not: the line could be two columns wider than the terminal.

The test that found it was timing-dependent — it passed on a fast machine
and failed on a slow one — so the meter is controlled in the test now (a
fixed sample) and a second test records a slow machine's times and says the
count survives at fifty columns. The test states the rule; it does not
state the speed of the machine that ran it.

## 18. The clock's question put a gone answer back on the line

**Found, measured, and fixed.** The window's clock asks the daemon whether
it is there (`bins/rgxy/src/gui.rs`, `tick`), and the answer carries the
daemon's whole status — the machine's facts and the last answer's with
them. The window took the status as it came (`apply_one`, the `Reply::Who`
arm), so a snapshot put the last answer's count, layer, backend and mark
back on the line — over a list that was gone.

Measured, through the window's own reply seam, with the answer's facts in
the status and the field emptied: the line said `content · adapters · TV`
over an empty list. The count was already gone (the line shows it only
while there is a question on the screen), and the layer, the backend and
the mark were not.

The rule is the status's own two kinds of fact: the clock's question is
about the **machine** (whether the daemon is there, how big its index is,
what the local index is doing), and the answer's facts are the ones the
window is showing (`keep_the_answer`). The warnings are the daemon's own
words and they travel with the question — the same words the reply carries
in its messages — so they are not kept and not lost.

## 19. The counts said one thing and meant another

**Found, measured, and fixed.** The vocabulary knew only the plural: one
result was "1 results" (`crates/launcher/src/text.rs`, `results`), one
entry was "1 entries", one file or folder was "1 files and folders" and one
byte was "1 bytes". Measured on this host, with the real footer over the
terminal's own index: the footer's label was `1 results · names` — the
count of one file, spelled with the plural of many.

The rule is the model's now (`text.rs::counted`): a counted thing is said
in the number's own number. The words are the vocabulary's (`result` and
`results`, `entry` and `entries`, `byte` and `bytes`,
`terminal_file_and_folder` and `terminal_files_and_folders`) and the number
is the model's own spelling (grouped in threes, the way `thousands` spells
it). The two faces say it the same way: the terminal's footer and the
window's line under the field, each with a test of its own.

The programs that write to a terminal have the same rule in the engine
(`rgy_engine::counted`), which the CLI, the daemon and the bench tool use:
the CLI's "indexed 1 entry" and "reusing index X (1 entry, built 4m)", the
daemon's the same, and the bench tool's "record 1: 1 byte". Their numbers
stay **raw**, because the CLI's numbers are ripgrep's (measured against
`rg --stats` on this host: ripgrep says "1 matches" too, and the command is
rg-compatible). The launcher's counts are grouped, and the two rules live
apart because the model's is `no_std` and has no dependencies on purpose,
and the engine is not in its graph.

Two things changed with the launcher's rule, and both are in the record
because they are facts about what the user reads:

- The index's entries and the file's bytes are **grouped** now ("1.234
  entradas", "10.485.760 bytes"), where they were raw. They were the last
  two counts the launcher wrote without the model's spelling.
- The sentences that carry a count inside them lost the noun, and the count
  carries it now (`local_cached`, `local_scanned`, `binary_file`): "index
  built, 2 min old, 1,234 entries" and "binary file · 32 bytes" are said
  the same way, and one of them is "1 entry" and "1 byte".

And one number keeps its size: a file's size is a `u64`, and an `as usize`
would have truncated it on a 32-bit build — a wrong fact, which the tree's
own rule says is worse than no fact. The rule therefore takes a `u64` (the
launcher's own counts are a `usize` and are widened into it), and
`thousands` keeps the signature it had.

**Closed later, in §25:** the walk's progress line
(`crates/discovery/src/interrupt.rs`, "N dirs, M entries") was plural only.
Measured on this host, over a root with one file, the line does not appear
at all — the walk is over before the first progress tick (the daemon
reports every half a second) — so the singular needed a walk with one
directory and one entry that lasts longer than that tick, a stalled share:
rare rather than impossible. It counts in its own number now, and the rule
is written once more there because the crate is a lower layer that cannot
reach `rgy_engine::counted`; a test says one directory is one directory.

## 20. The documents that were behind the code

**Found, measured, and fixed.** The manual's "two faces" said the window
was Windows-only — "there is no Linux or macOS window yet, and a Linux
machine with a desktop gets the terminal interface like every other one" —
and the same paragraph said the window opens on "two taps of Control". The
code says otherwise on both counts: `bins/rgxy/src/platform.rs` names the
backend (`rgy-launcher-windows` on Windows, `rgy-launcher-x11` on Linux
and FreeBSD), and the default shortcut is `Alt+Space`, one registered
chord, not a double tap (`rgy_launcher`'s `Hotkey::default`). The README
said so too ("a floating window on Windows, Linux and FreeBSD"); the
manual was the only document that said otherwise, and it said it twice.

The X11 document said the settings panel has "twelve rows": the panel
draws the model's list (`rgy_launcher::SETTINGS`), and that list holds
**twenty-two** rows — thirteen settings and the nine keys the user can
bind (measured: `SETTINGS.len()`). The thirteen are stepped with
Left/Right and the nine wait for the key that will do the thing.

The same document's example put **two** `hotkey` lines in the settings
file, and so did the manual's: there is one `hotkey` key and the last line
wins, so the two shapes are alternatives and not two lines to put in the
file. A user who copied the example got the second shape and not the one
they read.

## 21. The tools' own help against the documents

**Found, measured, and fixed.** The tools describe themselves in their
`--help` ✓ and the manual describes them in tables ✓ — and the two had
drifted apart, in both directions.

- The launcher's `--limit` was not capped where the protocol caps it
  (`rgy_proto::MAX_LIMIT`, 100 000): the daemon's reader clamps the
  request ✓, and the CLI clamps it too (`searchctl`'s `clamp_limit` ✓), but
  the launcher's local route did not — so the same flag had two answers
  depending on which route answered. The CLI's own comment says the rule
  ("the same flag, the same tool, two answers" ✓); the launcher now has
  the same function with the same reason ✓, and a test says so ✓.
- Neither `--help` said the cap the code applies ✓ — the manual says it
  twice ✓ ("capped at 100 000" ✓) and the tools said nothing ✓. Both
  helps say it now, in the manual's spelling ✓ (one number, one way of
  writing it ✓).
- The manual's `searchctl` table did not carry `--cpu` ✓ — a real flag ✓
  that the tool's own help lists ✓ — and the manual's list of the
  autostart's commands did not carry `rgy-autostart start` ✓ (the tool
  has it ✓: "start the registered daemon in this session" ✓).

The comparison was made over all five tools' own help ✓ (`rgxy` ✓,
`searchctl` ✓, `searchd` ✓, `rgy-autostart` ✓, `zen-rs` ✓) against the
manual's tables ✓. The manual has tables for three of them ✓ (`searchctl`
✓, `searchd` ✓, `rgxy` ✓) and a list for the autostart's commands ✓;
`zen-rs` has neither ✓ — the manual names it twice ✓ (in the install list
✓ and beside the paths it lists ✓) — and it has no drift ✓. The `searchd`
table matched ✓; the `rgxy` table did not ✓ — its `--limit` row left the
cap out ✓ — and that is one of the findings above ✓.

## 22. The preview read the file on the thread that draws

**Found, measured, and fixed.** The terminal's preview read the file where
the frame is drawn (`bins/search-ui/src/ui.rs`, the `Preview` arm of
`App::run_action` calling `preview::of`). A file on a share that is not
there blocks the read for the SMB timeout, and while it blocks the frame
does not answer anything. The window never had the defect: it reads on
`PREVIEWS` and says `reading…` meanwhile.

**The defect, measured, with the same driver and the code before this
change.** A named pipe stands in for the share that is not there: an
`open` for reading waits for a writer, and nobody ever writes. Typed into
the interface on a pseudo-terminal, `Ctrl+P` on that file, and then one
key more:

```
OLD + FIFO   said_reading=False  answered_the_keyboard_while_reading=False
NEW + FIFO   said_reading=True   answered_the_keyboard_while_reading=True
NEW + file   said_reading=True   preview_landed_while_idle=True  answered=True
```

The first line is the defect: no panel, and the key pressed after `Ctrl+P`
was never drawn — the terminal was frozen with the frame it had. The
second is the fix, with the read still blocked: the panel says `reading…`
and the field takes the `x` (`❯ notasx` in the frame). The third is the
answer landing with nobody typing.

**What was changed.** The read is the machine's work now
(`ui.rs::Previewer`: one thread, one job at a time), the panel says
`reading…` while it waits (`preview::pending`), and the answer lands in
the panel that asked — never over a menu or the settings panel opened
meanwhile, and never for another file, because the panel is showing this
one. And the loop had to learn to look: a read that finishes while nobody
types is invisible to a blocking `read()`, so the loop waits on a bounded
tick (`term::TICK`, 100 ms) and does three things with it — a key, a
resize (`term::resize_event` against the size the frame was drawn at), or
the machine's news (`App::take_news`).

The frame of the happy-path run also carries what the earlier blocks of
this pass put there: `1 result · names` (the count in its own number, §19)
and `2 files and folders` (the header's count, the same rule).

**The driver** is `tools/tui_pty.py`, the model `vtprobe_pty.py`: it puts
the interface on a pseudo-terminal — which is born 0×0 and has to be given
a size, or the frame is never drawn — starts a `searchd` on a socket
beside it, types the query, sends `Ctrl+P`, and watches the frame. Two
details of it are worth writing down, because both cost a wrong answer
first: a `killpg` on the daemon's process group kills the driver itself
(the daemon shares the driver's group; only the child is in a session of
its own), and a terminal with no size draws no frame at all.

**Not measured: the Windows console.** The driver needs a pseudo-terminal;
the conhost path of the read loop does not expose one to a script, and the
Windows half of the loop (a key record read through `ReadConsoleInputW` or
the VT byte path) was compiled and unit-tested but not driven end to end.
That is the same limit the 2026-11-07 report recorded for the paste, and
it is recorded rather than hidden.

## 23. The terminal's `>daemon` only said the command

**Found, measured, and fixed.** The window starts the daemon (`>daemon`:
`rgy-autostart install` beside the launcher, and on Windows the scheduler's
run), and the terminal said what to type instead — "start the daemon with
`rgy-autostart install`" — because its seam had no way to start one. The
two faces were one document apart: the same command, the same tool, and
the terminal left the work to the reader.

The seam has it now (`runner::Runner::start_daemon` and `daemon_news`), and
the terminal asks the same tool the window asks, with the same
`current_exe` (`bins/rgxy/src/gui.rs` passes the launcher's own program, so
`tool_beside` finds the tool beside it). The tool runs to the end, so it
runs on a thread of its own: the panel says the daemon is starting at once,
and the tool's last word — or the reason it could not — lands on the same
panel when the loop takes it (`App::take_news`), never over a panel the
user opened meanwhile.

**The gate is the module's, and the gate is historical.** `mod
start_daemon` is `#[cfg(any(windows, target_os = "linux", target_os =
"freebsd"))]`, so the terminal's method carries the same gate; on macOS it
answers with the sentence that names the command. The gate is **not** the
platform's: `rgy-autostart` ships a launchd agent for macOS
(`crates/autostart/src/main.rs`, and `start_daemon.rs` says so itself: "on
Linux and macOS the install starts the daemon itself"), so the tool is
there and the module is gated because only the window called it — and the
window is not compiled for macOS. That is the decision the earlier note
left open, and it stays the owner's: widening the gate would make the
terminal start a daemon on macOS, which is a product decision and not this
pass's. What this pass does is make the gate visible and say what it
costs.

**Four tests**, over a machine the test owns: the panel says it is starting
and the last word lands; the answer does not replace a panel opened
meanwhile; a refusal is the machine's reason on the panel; and with no
machine the sentence still names the command (which is what every existing
test starts from — the old behaviour is the no-machine behaviour, and it
stays true where it was true).

**Not measured:** the four tests are the seam's, not a live session's — a
daemon registered on the machine running the suite is a daemon the suite
changed. The tool itself is `rgy-autostart`'s, with its own suite
(`tests/autostart.rs`), and the terminal calls it the way the window does.

## 24. The daemon could not be started on the host where the terminal is the launcher

**Found, measured, and fixed.** The gate on `mod start_daemon` was
`#[cfg(any(windows, target_os = "linux", target_os = "freebsd"))]`, and
§23 recorded that the gate was historical: the tool ships for macOS
(`crates/autostart/src/main.rs` writes a launchd agent, and
`start_daemon.rs` says "on Linux and macOS the install starts the daemon
itself"), and the module was gated because only the window called it — and
the window is not compiled for macOS. The consequence was the worst
possible one: **on macOS the terminal is the launcher** (the README says
so), so the one face the host has was the one that could not start a
daemon, and `>daemon` there said "type `rgy-autostart install`".

The gate names the four hosts now — Windows, Linux, FreeBSD and macOS —
and the terminal's method carries the same gate, so `>daemon` starts the
daemon where the tool exists and answers with the command where it does
not. Proven where it matters, on the target and not on the host:
`cargo check -p rgxy --target x86_64-apple-darwin` is clean with the
module compiled in, and it was the gate that would have caught a wrong
`cfg` — the file had never been compiled for macOS.

**A wrong first attempt, in the record because it is the lesson.** The
first pass widened every `cfg(any(windows, linux, freebsd))` in
`tui_actions.rs` — thirteen of them — and the ones that belong to
`open`/`open_folder`/`reveal`/`copy_path` are gated for another reason:
they call `crate::platform::backend`, which macOS does not have. The tree
did not compile for macOS, the file was reverted, and the five sites that
are the daemon's were widened one by one. A `cfg` that looks like the
same sentence in two places can be two different facts.

## 25. One directory is one directory

**Found, measured, and fixed.** The walk's progress line
(`crates/discovery/src/interrupt.rs`, `pub fn line`) was
`format!("{} dirs, {} entries", …)`, so a walk over one directory was
reported as "1 dirs". §19 left the singular open because on this host the
line never appears over a small root — the walk is over before the first
progress tick, the daemon reporting every half a second — so seeing the
wrong number needed a stalled share, a case rare rather than impossible.
The engine's rule (`rgy_engine::counted`) is what the programs that write
to a terminal ask, and this crate cannot reach it: the crate is beneath
the engine, and the engine depends on it.

The rule is therefore written once more, small, where it is needed
(`fn counted` in the same file, with the note saying why it is repeated),
and it carries the rule's test: `the_progress_line_counts_in_its_own_number`
holds "1 dir, 1 entry" and "3 dirs, 40 entries". The old expression is
arithmetic and not a run — `format!` with `1` and `1` gives "1 dirs,
1 entry" — which is exactly what a test on the new line refuses. A lower
layer that repeats a rule has to carry the rule's test with it, or it
carries half of the rule.

## 26. An interrupted read is not the daemon's answer

**Found by the gate on the box, measured, and fixed.** The workspace's
suite failed there with

    the daemon answered badly: Interrupted system call (os error 4)

from `daemon::tests::a_daemon_that_says_nothing_does_not_hold_the_launcher`.
The daemon was healthy; the **read** had been interrupted. A signal — a
`SIGCHLD` from a child another test started, a timer, anything the
platform chose — arrives while `SocketTransport::fill` waits, and the read
comes back `EINTR`. `fill` passed every errno it did not name to the
caller, so an interruption was reported as a bad answer from the daemon.
The write path (`SocketWriter::write_until`) had said since it was written
that an interrupted call is not an answer; the read path had not said it,
and nothing was holding the two to the same sentence.

Two things are fixed, and the second is the one the first fix nearly
missed. The `EINTR` is retried (`interrupted_with_time_left`), and the
retry is given **what is left of the window, not the window again**: a
socket's timeout is per call, so a timeout armed once before the loop
would hand the retry the whole deadline over, and the caller would wait
longer than it asked for — the rule the write path already keeps by
arming inside its own loop. `window_left` is now the single place that
says what is left of the window, and both transports ask it on every
turn, so the read cannot drift from the write again.

The rules are pinned and the syscall is not: `window_left` and
`interrupted_with_time_left` each carry a test
(`the_window_a_turn_is_given_is_what_is_left_of_it`,
`an_interrupted_read_is_retried_only_while_there_is_time`), and an `EINTR`
cannot be delivered in this crate's tests — a signal whose disposition is
"ignore", which is what `SIGCHLD` has by default, does not interrupt a
blocking read, which was measured: a first test that spawned a child
passed on the code that had no retry at all, and was thrown away. The
control is the real run: the same box, the same suite, red at `addc3ec`.
Because the interruption belongs to the platform's timing and not to the
input, a green run after the fix is evidence and not a proof — what is
proved is the rule, and the rule is what those two tests hold. On this
host the whole of this code is `#[cfg(unix)]` and is not compiled at all,
so the host's own suite says nothing about it either way; what was checked
here is that it compiles, with the tests, for a target where it exists:
`cargo check -p rgy-proto --all-targets --target x86_64-apple-darwin`.



## 27. What was verified, and what was not

Verified on this host (Windows, `cargo 1.100.0` / `rustc 1.100.0`):

- `cargo fmt --all -- --check` — clean;
- `cargo clippy --workspace --all-targets --locked -- -D warnings` — clean;
- `cargo build --workspace` then `cargo test --workspace --no-fail-fast
  --locked` — **3958 passed / 0 failed / 13 ignored / 84 suites**. The build
  comes first because the e2e harness refuses to test a binary older than
  the sources it is built from, which is its own rule, and it is not a
  failing test when it says so;
- `cargo check -p rgxy --target x86_64-apple-darwin` — the host with no
  window, where the `dead_code` silence was removed and the OSC 52 branch
  lives: clean, no dead code;
- `cargo check -p rgy-proto --all-targets --target x86_64-apple-darwin` —
  the crate whose whole socket path is `#[cfg(unix)]`, and therefore the
  only way this host compiles the code §26 changed, its tests included:
  clean;
- `cargo check -p rgy-launcher --no-default-features --target
  x86_64-unknown-none` — the model on a target with no operating system
  under it, where the panel's list now lives: clean;
- `scripts/check-egm-contracts.sh` — the twin, run from this session's
  shell: 58 contracts, 0 failures, and its `--self-test` — 57 cases, 0
  failures; `--fix` regenerated the index for the `tools/EGM.md` this pass
  corrected;
- `tools/tui_conpty.py` — the measurement §28 is about, and its control.

On the Linux box (CachyOS, `rustc 1.98.1` / `cargo 1.98.1`, rustfmt 1.9.0,
10 cores) the tree goes as an offline bundle, because the Forgejo asks the
box for credentials. The run at `addc3ec` is the one that found §26, and it
was red: `TEST_EXIT=101`, the one failing binary being the daemon test that
read an interrupted `EINTR` as a bad answer from a healthy daemon.

The scratch had to be moved before a run of this tree could be read, and
both reasons are measured rather than assumed. `/tmp` there is a tmpfs with
a user quota that was already spent on 6.3 GB of archives left by earlier
work: `dd` of one megabyte into it answers "Disk quota exceeded" and exits
1, and because the suite makes its fixtures through
`std::env::temp_dir()`, three tests failed on a quota that has nothing to do
with them and the log itself stopped mid-line — which is what ended the
first two attempts at this run, not the tree. `/home` and `/var/tmp` are
ZFS datasets with `utf8only=on`, which refuses the very filename
`rgy-pick`'s own test exists to carry (`EILSEQ`, errno 84). The scratch was
moved to `/dev/shm`, which takes both, and the run is this one:

- `cargo fmt --all -- --check` — clean;
- `cargo clippy --workspace --all-targets --locked -- -D warnings` — clean,
  with the C dependencies (mimalloc, libsqlite3-sys) that this host cannot
  cross-compile;
- `cargo build --workspace` then `cargo test --workspace --no-fail-fast
  --locked` — **3804 passed / 0 failed / 12 ignored / 84 suites**, the same
  84 targets as this host, with the platform-gated tests differing and 0
  failed on both. The daemon test that opened §26 passes there, and so do
  the two the fix brought
  (`an_interrupted_read_is_retried_only_while_there_is_time`,
  `the_window_a_turn_is_given_is_what_is_left_of_it`);
- `scripts/check-egm-contracts.sh` — 58 contracts, 0 failures, and its
  `--self-test` — 57 cases, 0 failures;
- `cargo check -p rgy-launcher --no-default-features --target
  x86_64-unknown-none` and `cargo check -p rgxy --target
  x86_64-apple-darwin` — clean.

Those Linux counts were measured over `1e43bd3`, and they stand for this
commit because this one changes no Rust: what it carries is the Windows
driver (`tools/tui_conpty.py`), the `tools` contract and this record, which
`git status` says is the whole of it.

The clone the box runs is at `/home/danalec/rel-work/rgy`; it was gone from
the machine and was seeded again from the bundle — over `e1b4bfd`, over
`cb45468`, and over each commit since.

**Not verified here:** a live console session. The paste was measured
through the real decoder and the real painter — the code that decides what
the terminal is given and what it writes — and not through a keystroke in
a live window; the conhost path's own limit (a legacy console in raw mode
cannot paste at all) is the one recorded in the
[2026-11-07 report](./2026-11-07_DRIFT_REPORT.md) and is unchanged by this
pass.

**The preview is closed, and how.** §22 recorded the terminal reading the
file on the thread that draws. It reads on a thread of its own now
(`Previewer`, with `preview::pending` for the wait and a tick in the read
loop), and the proof is a pseudo-terminal driven by `tools/tui_pty.py`:
the file's line lands with no key pressed between the ask and the answer.
The same driver is not proof everywhere — see the limit below.

**Left open, on purpose:** nothing of the read loop. What §27 used to record
here was that the Windows half of it was not driven by the driver, because
"a pseudo-terminal is a Unix object and conhost does not offer one" — and
that sentence was wrong: Windows has `CreatePseudoConsole`, and the interface
already knew it (`PSEUDOCONSOLE_WINDOW_CLASS` in
`bins/search-ui/src/term.rs` chooses the VT byte read path when it is on
one). §28 closes it with a driver and a measurement. The 2026-11-07 report's
own limit — a legacy console in raw mode cannot paste at all — is a fact
about that console and is unchanged by this pass.

## 28. The Windows half of the read loop is driven

**Found by the record's own sentence, measured, and closed.** §27 said the
Windows half of the read loop was held only by tests that build a console
buffer, because "conhost does not offer" a pseudo-terminal. Windows does
offer one: `CreatePseudoConsole`, and the interface already asks whether it
is on one. What was missing was the driver, and `tools/tui_conpty.py` is it —
the same question `tools/tui_pty.py` asks on unix, on a pseudo-console of a
size, with keys written into its input and the frame read back from its
output.

Two things stood between the driver and a frame, and both are measured
rather than assumed.

**A child on a pseudo-console inherits the driver's handles.** The first run
drew nothing and the child left with code 0, which
`bins/rgxy/src/main.rs`'s `run_tui` explains: it returns success without
writing when `stdout().is_terminal()` is false. The child *was* on the
pseudo-console — a `cmd /c "echo … >CON"` arrived on the pseudo-console's
pipe, and `>CONOUT$` with it — while its plain stdout went to the driver's
own pipes, because a process created on a pseudo-console inherits the
standard handles of the process that created it and this driver runs under a
shell whose handles are pipes. The driver therefore opens the console's own
handles by name (`CONIN$`, `CONOUT$`), makes them the standard handles,
marks them inheritable and starts the program on them: the shim `script(1)`
is on unix, and it hands over the terminal instead of pretending to be one.

**The program is a grandchild, and a grandchild outlives a killed parent.**
The driver ends the trampoline, so the program is put in a job object whose
members are killed when the handle closes, the driver sweeps whatever is
left, and the count of leftovers is part of the printed answer.

Measured on this host, over the tree's own build:

    daemon_up=True frame_up=True nothing_before_asking=True keys_arrived=True
    said_reading=True preview_landed_while_idle=True redrew_after_resize=True
    bytes_read=2463 child_exit=None leftovers=0

and the control is the tick itself: the same driver against a build whose
`term::TICK` is 600 s instead of 100 ms answers

    keys_arrived=True said_reading=True preview_landed_while_idle=False

— the keys still arrive and the preview does not land while nobody types,
which is the property the tick exists for. The resize is reported and is
**not** evidence of the tick: it was redrawn with the tick at 600 s too,
because a resize wakes the loop by itself (`ENABLE_WINDOW_INPUT` delivers a
`WINDOW_BUFFER_SIZE_EVENT`), so it is printed as a fact and left out of the
pass. The unix driver's `--fifo` control, which measured the defect at the
time, stands as it was.

**Not a gate yet.** `tools/tui_conpty.py` needs a Windows host and a
pseudo-console, and no CI job runs it; making it one is a step of its own.
The 2026-11-07 limit about a legacy console in raw mode and paste is a fact
about that console and is unchanged.
