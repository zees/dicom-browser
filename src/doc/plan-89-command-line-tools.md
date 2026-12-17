# Plan 89 — Command-line tools: query, retrieve, de-identify, scripts

Status: **proposed** (2026-12-14). Nothing is built. Decisions that need
confirmation are in §9.

## Goal

Use the browser's query, transfer and de-identification code for bulk work,
without a window:

```text
dicom_browser query    <target> [filters]
dicom_browser retrieve <target> [selection] --to <target>
dicom_browser deident  <file|folder>... -o <folder>
```

The target decides the protocol. §6 evaluates Rhai scripts, as the DICOM
Gateway uses them, for what options cannot express.

Out of scope: drawing defacing geometry without a viewer (§5.5), *replace the
originals* from the command line, server-side pushes (C-MOVE to a third AE,
SEND-RS), FHIR targets (§3.1), a daemon or scheduler (cron and Task Scheduler
exist).

## 1. What exists

| Needed | State |
|---|---|
| Headless dispatch | `main.rs` sends `rt2seg` to `cli.rs` before the single-instance hand-off, logging and eframe (plan-75 §4.1). The Linux release binary links only libc, libm and libgcc, and `rt2seg --help` runs without a display. |
| Target → protocol | `backend::classify_address`, `resolve_address`, `build_backend` |
| Query | `DicomBackend::query_studies` / `query_series` / `query_instances` on all four backends. Stored queries (plan-83) run through `raw_find`, DIMSE and DICOMweb only. |
| Transfer | `trans_move_worker::run_direct_send`: shards, retry with backoff, images before RTSTRUCT before RTPLAN before RTDOSE. A folder is a target like any other. |
| De-identification | `dicomhelper::deident`: no egui, no backend. `Deidentifier::apply(&self, …)` can run in parallel. Saved and exported profiles are JSON. |
| Job loop around the engine | `anonymize_worker.rs`: output folders, Strict report, failure handling. Its types live in `ui/anonymize_tab.rs`. |
| Scripts | Gateway plan 33: `pipeline/{script,dataset,params}.rs`, about 1,300 lines with tests. Nothing here. |

### What gets in the way

1. **The workers take `egui::Context`**, only to request a repaint. The job loop
   of the anonymizer also depends on tab types.
2. **The anonymizer handles one patient per job.** `DeidConfig` holds one fixed
   replacement ID. Run over a folder with 50 patients, it would merge them into
   one. This is the main design work (§5.2).
3. **Windows.** Release builds are GUI programs. `rt2seg` already attaches to the
   terminal and returns its exit code; whether the shell waits depends on how it is
   started (§3.4).
4. **`Config::load_or_default` is not read-only.** It creates `connections.toml`
   when missing, and turns a damaged file into an empty configuration without a
   word. The command line needs a reader that writes nothing and reports errors.
5. **Transfer progress names an instance by its Instance Number only.** A list of
   failed instances needs the SOP Instance UID.

## 2. Structure

```text
src/cli/            parsing, output, exit codes; one file per command
  mod.rs  target.rs  output.rs  query.rs  retrieve.rs  deident.rs  rt2seg.rs
src/jobs/           the work itself, shared by GUI and CLI; no egui, no ui::
  mod.rs  transfer.rs  deident.rs
crates/dicom-script/   phase 5: Rhai engine and `Dataset` (§6)
```

- The workers' `ctx: egui::Context` becomes `notify: Arc<dyn Fn() + Send + Sync>`,
  the pattern `zip_writer::run_zip` already has. The GUI passes a repaint, the
  CLI nothing.
- `trans_move_worker.rs` moves to `jobs/transfer.rs`. `InstanceDone` gains
  `sop_uid`.
- `anonymize_worker.rs` is split: `build_engine`, the run loop, output paths and
  the Strict report go to `jobs/deident.rs`. The GUI keeps preview, header scan,
  reference check and *replace the originals*.
- `AnonymizeItem`, `AnonymizeRequest` and `Destination` move with the job.
- `tools/check-layering.sh` gets a rule: `src/jobs` uses neither `egui` nor
  `crate::ui`, and only moved code's leftovers may name `crate::app`.

The CLI then runs the code the GUI runs, as with `rt2seg`. It does not fake an
`egui::Context`, which would work today but hides the dependency.

**One binary, no library split.** A separate CLI binary would mean turning the
root package into a library, or compiling it twice (the release binary is 83 MB).
It would gain nothing on Linux, where the GUI libraries are loaded on demand.

**Parser: `clap` 4 (derive).** The gateway uses it, and five commands with shared
options are too much for the hand-written parser. `rt2seg` keeps its own parser
and behaviour. clap exits with 2 on a usage error, which means "warnings" here, so
the error is caught and mapped to 1.

## 3. Common behaviour

### 3.1 Targets

| Form | Protocol |
|---|---|
| `AET@host:port`, `dimse://…` | DIMSE |
| `dimses://AET@host:port` | DIMSE over TLS |
| `http(s)://host/path` | DICOMweb |
| a path | folder |
| `conn:<name>` | a saved connection, case-insensitive. New. |

An address that equals a saved connection's uses that connection's settings
(calling AE title, C-MOVE, TLS certificate, token), as the address bar does. One
line on stderr says so. `--no-config` ignores saved connections. An unknown or
ambiguous name is an error, and so is a target for which `address_problem`
gives a reason. `localhost:104` must not index the working directory.

**No FHIR target.** FHIR only adds another way to search; the images come over
DICOMweb anyway, so the DICOMweb address is the target. An `http(s)://` address is
therefore always DICOMweb, also when a saved FHIR connection has the same address, and
`conn:<name>` naming a FHIR connection is an error that asks for the DICOMweb address.
`resolve_address` matches saved connections of any kind by address, so the CLI passes it
the list without the FHIR ones.

Overrides: `--calling-aet`, `--move-port`, `--tls-cert`, `--tls-key`. A token comes
from `--token-file` or `DICOM_BROWSER_TOKEN`, never from an option value, which
other users can read in the process list.

**C-MOVE:** the backend binds the receiving port when it is built and only logs a
failure. The CLI checks for it and stops with "port N is in use (is the browser
open?)", instead of failing every instance.

### 3.2 Output and exit codes

Results go to stdout; progress, log and errors go to stderr. Progress is drawn only
when stderr is a terminal. Nothing is written to `config_dir()/logs`. A closed pipe
(`… | head`) ends the command quietly.

| Code | Meaning (the same as `rt2seg`) |
|---|---|
| 0 | done |
| 1 | error, nothing written or sent; also wrong usage |
| 2 | done, with warnings |
| 3 | partly failed: some instances were not retrieved, sent or written |
| 130 | interrupted |

A query with no match is code 0 with empty output. `--report <file.json>` writes a
versioned document with stable keys, also on failure.

### 3.3 Interruption

The first Ctrl-C (and SIGTERM) sets the cancel flag the jobs already have: running
instances finish, temporary files go, the report is written. The second ends at
once. This adds the `ctrlc` crate. Files are written atomically, so an interrupted
run leaves no truncated ones.

### 3.4 Windows

As `rt2seg` today: the same `dicom_browser.exe`, `attach_parent_console()` before any
output, and the exit code from the process. The new commands share that code; no
launcher and no second file.

A shell may return to the prompt before a GUI program has ended, which matters more for a
long `retrieve` than for `rt2seg`. `doc/cli.md` keeps the advice from `doc/tools.md`
(`| Out-Default` in PowerShell) and adds `Start-Process -Wait`. The manual checklist
covers a long command. A console launcher stays possible if this proves a nuisance.

### 3.5 Together with a running browser

The CLI never takes part in the single-instance hand-off. Both may use the same
folder index: it is in WAL mode with a 5 s busy timeout. The "leftover sidecar"
warning a second process logs is then misleading and drops to `debug`. Phase 2
tests two processes scanning one folder at once.

The instance cache and the archive tree cache are not used.

## 4. Query and retrieve

### 4.1 `query`

```text
dicom_browser query <target>
    [--patient-id ID] [--patient-name 'DOE*'] [--date 20260101-20260331]
    [--modality MR] [--accession N] [--description TEXT]
    [--level study|series|instance] [--study UID]... [--series UID]...
    [--query-file FILE|NAME] [--format table|csv|jsonl|json|uids] [--all]
```

- The filters fill a `StudyQuery`, so they work on DIMSE, DICOMweb and folders. `--level series`
  and `instance` walk down from the studies found. `--study` skips the study query.
- `--date` also takes the query editor's presets (`today`, `last_7_days`, … from
  `qr_keys::DatePreset`).
- `--query-file` runs a stored query (plan-83), by path or library name, through
  `raw_find`. DIMSE and DICOMweb only.
- A query without any filter needs `--all`. An unfiltered query against a PACS is
  usually a typo.
- `jsonl` is the format for other programs: one object per row with the UIDs and
  the main attributes, written as rows arrive. `uids` is one UID of the level per
  line.

### 4.2 Filters the archive ignored

An archive may ignore an optional key (Study Description, Modalities in Study) and
return more than was asked. In the GUI the user sees that; a bulk retrieve would
copy it all. So every returned row is checked with `qr_keys::value_matches`:

- does not match → dropped, counted, warning, exit code 2;
- cannot be judged, because the archive did not return the attribute → `query` keeps
  it with a warning; `retrieve` stops before transferring, unless
  `--accept-unchecked` is given.

The folder backend also lets studies without a date pass a date filter. The same
check catches them.

### 4.3 `retrieve`

```text
dicom_browser retrieve <source> --to <target>
    [the filters of query] [--study UID]... [--series UID]... [--studies-from FILE|-]
    [--series-modality CT,RTSTRUCT]... [--max-studies N] [--dry-run]
    [--skip-existing] [--layout patient-study-series|patient|flat] [--report FILE]
```

- `--to` is a target like the source. A folder downloads, an archive forwards, and a
  folder as the source sends. One command covers all three, because
  `run_direct_send` does.
- `--modality` selects **studies that contain** the modality and then takes them
  whole, RT objects included. `--series-modality` takes only those series.
- Studies are transferred one after another; the transfer runs its shards in
  parallel within a study. Memory stays bounded, and an interrupted run has complete
  studies.
- `--skip-existing` asks the target which instances it has and sends the rest. This
  is how a run is resumed. It only sees what the target's query reports.
- `--dry-run` prints what would be moved. Above `--max-studies` (default 100) the
  command stops before transferring.
- The report lists each failed instance with its UIDs and the reason.

Uses such as a nightly copy or a UID list need no script:

```sh
dicom_browser query conn:PACS --date today --modality MR --format uids |
  dicom_browser retrieve conn:PACS --studies-from - --to /data/in
```

## 5. De-identification

### 5.1 `deident`

```text
dicom_browser deident <file|folder>... -o <folder>
    [--preset full|strict|research|pseudonymize | --profile FILE|NAME]
    [--rule 'path=value']... [--patient-map FILE.csv | --patient-id ID [--patient-name N]]
    [--seed-file FILE] [--write-map FILE.csv] [--jobs N] [--append] [--dry-run]
    [--report FILE]
```

Input is files on disk. From an archive: `retrieve`, then `deident`. Reading from an
archive directly (`--from`) would keep the identifiable copy in a private temporary
folder that is always removed; that is a follow-up.

### 5.2 Several patients

`jobs::deident` reads all headers first (up to Series Instance UID), groups the files
by Patient ID, and builds **one engine per patient, sharing one UID map**. The engine
itself does not change; `config.rs` already names this extension point.

| Identity comes from | Rule |
|---|---|
| nothing given | a pseudonym per patient: `ANON-` + 12 hex digits of SHA-256(seed, original ID), also used as the name |
| `--patient-map` | CSV `original_id,new_id[,new_name]`. A patient that is not listed, or two patients given the same new ID, stops the run |
| `--patient-id`, or a fixed ID in `--profile` | only for a single patient. With more than one the run stops |

All of this is checked before anything is written. Two patients that would get the
same pseudonym also stop the run. Files without a Patient ID are grouped by study, so
that two unknown patients are never merged; the report counts them.

`ShiftToAnchor` uses each patient's earliest study date, and `ShiftRandom` gives each
patient its own offset.

### 5.3 The seed

Without `--seed-file` (or a seed in the profile) each run draws a random one, so two
runs cannot be linked. With it, a later run gives the same patients and UIDs the same
replacements. **The seed is re-identification material**: whoever has it can try
Patient IDs until one fits. It is therefore read from a file, never taken as an option
value or printed. `--write-map` writes original → new IDs, readable only by the user,
and refuses a path inside the output folder.

**A weakness found in today's GUI:** with *Shift randomly* and no seed, `build_engine`
uses the Patient ID as the seed. The offset then depends on nothing but the Patient
ID, so anyone who knows or guesses it can compute the offset and restore the dates.
The job must always use its own random seed. Fix this in the GUI independently of this
plan (§7, phase 0).

### 5.4 Safety of a run

- The output folder must be empty or new, unless `--append`. It may not contain, or
  lie inside, an input.
- Only written DICOM objects appear in the output. Non-DICOM files and `DICOMDIR` are
  skipped and counted.
- Folder names come from the new values (`output_dirs`).
- An instance the engine refuses is not written: exit code 3.
- `deident` refuses a profile in *Modify* mode, which would de-identify nothing.
  `pseudonymize` prints that it is not a PS3.15 profile.
- The report has the GUI's content (`RunReport`) and names no original identity or
  UID, so it can go with the data. Failed files are listed by path on stderr only.

### 5.5 Faces and burned-in text

The command line cannot place a cut plane. *Strict* already refuses images that may
show the face or carry burned-in text, and keeps doing so. The other presets write
them, as in the GUI, where the user sees a warning. Here the report counts them, using
`strict::face_risk` and `burned_in_risk`, and **the exit code is 2**. A batch of head
CTs must not end with a plain 0.

### 5.6 Speed

The GUI works on one thread, mainly because it can replace the originals. The CLI does
not, so instances run in parallel on `--jobs` threads (default: CPU cores, at most 8).
Each holds one object in memory; one thread collects the report.

## 6. Evaluation: Rhai scripts

### 6.1 What scripts would add

| Task | Without a script | Script worth it? |
|---|---|---|
| Nightly copy, UID list, one filter | options and a shell pipe | no |
| Set, add, delete attributes | `--rule`, profiles | no |
| Change depending on other values ("if Manufacturer is X, move (0019,xxxx) to …"), computed values, a lookup table | impossible: the rule language has no conditions | **yes: instance hook** |
| Choose by more than filters ("the newest CT with a plan, not the cone beams") | external program on `jsonl` | **yes: selection hook** |
| Whole workflow with decisions between steps | shell, PowerShell or Python around the commands | perhaps: `run` |

### 6.2 Why Rhai

The gateway chose it over Lua, Python and WASM (its plan 33), and the reasons hold
here: pure Rust, no interpreter to install, no file or network access unless given,
and built-in limits. Using it in both also means one script language, one `Dataset`
API and scripts that can move between them.

A small test program (release build, this machine, rhai 1.27 with `sync`; one object
with 120 private attributes and a 512×512 image):

| Measured | Result |
|---|---|
| Binary size, stripped | + 3.5 MB (the release binary is 83 MB) |
| Creating the engine and compiling a small script | 0.7 ms |
| Calling an empty hook | 0.25 µs |
| Hook that reads and writes one attribute | 3 µs |
| The same when the object is still shared, so it is copied first | 80 µs |
| Endless loop, stopped at 50 million operations | after 2.2 s |

Reading and writing the file costs far more than the hook. The object must be moved
into the script, not shared: with a large multi-frame object the copy would count.
`sync` is needed because hooks run on several threads.

Against it: one more language to document, an API that has to stay stable, and
debugging by `print`. And a script can put an identifier back into de-identified data
(§6.4).

### 6.3 Sharing with the gateway

The code goes into a new crate, `crates/dicom-script`: engine limits, `Dataset`,
`parameters()`, `derived_uid` and the other helpers. No egui, no backend. Ported from
the gateway, not rewritten. Both projects are AGPL-3.0 and use dicom-rs 0.10.

Only one thing ties the gateway's `Dataset` to it: the received instance that is
decoded on first use (`InstanceData`). The crate takes that as a trait. The gateway can
then use the crate as a git dependency and drop its copy. Until it does, the two can
drift, so the crate's tests include the gateway's example scripts, unchanged. The
additions planned in the gateway's plan 34 (`get_floats`, `get_ints`, DS values within
16 characters) are written once, here.

The switch in the gateway is a change of its own, planned there.

### 6.4 Level 1: hooks (recommended)

`--script FILE [--param key=value]... [--params FILE.toml]` on the commands:

| Hook | In | Does |
|---|---|---|
| `on_receive(ctx, ds)` | `deident`, `modify` | returns the changed dataset, or nothing for unchanged. The gateway's name and contract, so its scripts run here. An error fails that instance |
| `select(ctx, item)` | `query`, `retrieve` | returns whether to take a study or series; `item` is the row as `jsonl` prints it |

`modify` is the same command as `deident` in the engine's *Modify* mode, with output to
a new folder. It is needed because attribute fixes are the gateway's typical script,
and they have nothing to do with de-identification.

As in the gateway: a script declares its parameters, has no `import`, no `eval`, and no
access to files except `load()` from a folder named with `--script-files`. `ctx` has
`params` and `command`; association features (`emit`, `collect`, `mark`) fail with a
message saying they exist in the gateway only. A wrong parameter is an error here, not a
warning: nobody reads the log of a batch job first.

**In `deident`** the hook runs after the rules (engine step 7), before the Strict checks
and the provenance stamp:

- It sees the object **already de-identified**. The original values are not available to
  it, so it cannot copy them back by accident.
- It may not change the Patient ID, Patient Name, or the Study, Series, SOP Instance or
  SOP Class UID. That fails the instance.
- *Strict* refuses scripts. It drops rules today, but ignoring a script the user named
  would be wrong.
- The report names the script with its SHA-256 and counts the attributes it changed.

The engine stays free of Rhai: `Deidentifier` gets a hook parameter that is a plain
function.

### 6.5 Level 2: `run` (decide later)

`dicom_browser run script.rhai --target pacs=conn:PACS --target out=/data/x [--param …]`
runs a whole workflow:

```rhai
fn main(ctx) {
    let pacs = ctx.target("pacs");
    for study in pacs.query(#{ modality: "CT", date: "last_7_days" }) {
        let series = pacs.series(study.study_uid);
        if !series.some(|s| s.modality == "RTPLAN") { continue; }
        let r = pacs.retrieve(study, ctx.target("out"));
        if r.failed > 0 { log_warn(`${study.study_uid}: ${r.failed} failed`); }
    }
}
```

- A script reaches **only targets named on the command line**. Whoever starts it sees
  where data can go, and a script cannot send elsewhere.
- Functions wrap the jobs of §2: `query`, `series`, `instances`, `retrieve`, `deident`.
- No operation limit, since a run takes as long as it takes, but Ctrl-C stops it
  (`Engine::on_progress`).

It competes with the shell and Python, which can already combine the commands through
`jsonl` and exit codes, and which people know. Its advantages are Windows without extra
tools, one association pool and one report for the whole run.

### 6.6 Result

1. **Adopt Rhai, for hooks.** They do what neither options nor the rule language can,
   the cost is small, and the code exists.
2. **Build the commands first, without scripts.** They are useful alone, and hooks and
   `run` need them as functions.
3. **Decide on `run` after using the commands.** Build it if two or more real workflows
   turn out awkward in a shell.
4. Scripts in the GUI's *Modify / Anonymize* tab are a possible follow-up. They would use
   the same engine hook.

## 7. Phases

Each phase can be released on its own.

| # | Content | Done when |
|---|---|---|
| 0 | Fix the date shift without a seed (§5.3), in the GUI | unit test: two unseeded jobs for one patient give different offsets; a seeded one repeats its offset |
| 1 | `src/cli/`, clap, targets, read-only config, exit codes, Ctrl-C; `jobs/` with `notify`; a small `echo <target>` command to prove it all | `rt2seg` unchanged; layering check passes; GUI transfer, zip and anonymizer work as before |
| 2 | `query` | tests below; output documented |
| 3 | `retrieve` | folder → folder, folder → DICOMweb test server; resume works |
| 4 | `deident` | several patients, seed, map, safety checks |
| 5 | `crates/dicom-script`, hooks, `modify` | the gateway's example scripts run unchanged |
| 6 | `run` | only after the decision in §6.6 |

Documentation belongs to each phase: a new `doc/cli.md` (the `rt2seg` section of
`doc/tools.md` moves there), the `run` skill, and `CLAUDE.md` (`src/cli`, `src/jobs`, the
new crate).

New first arguments are reserved: `query`, `retrieve`, `deident`, `modify`, `run`, `echo`,
`help`, `--help`, `--version`. A file with such a name still opens as `./query`.

## 8. Tests

Machine-independent, on phantom exports, temporary folders and the local HTTP server of the
`rt2seg` tests. `config_dir()` and `cache_dir()` are passed in, so no test reads the user's.

- **Targets:** every form of §3.1; saved settings used and ignored; unknown name; a saved
  FHIR connection refused by name and skipped by address;
  `localhost:104` refused; a damaged `connections.toml` is an error and stays untouched.
- **Query:** one folder through every level and format; `jsonl` keys pinned; a server that
  ignores a filter (dropped rows, code 2); closed pipe.
- **Retrieve:** counts and layout; `--series-modality` against `--modality`; one failing
  instance → code 3 and its UID in the report; `--skip-existing` after an interruption sends
  only the rest; stops on unchecked filters.
- **De-identify:** three patients stay three; references between CT, RTSTRUCT and RTDOSE still
  resolve; no original ID, name or UID in any output file, file name or report (a byte search
  over the output); same seed, same result, also with `--jobs 1` and `8`; every refusal of
  §5.2 and §5.4 leaves the output folder untouched; a head CT gives code 2, with *Strict*
  code 3.
- **Scripts:** limits; the protected attributes; *Strict* refuses; no original value visible
  to the hook.

### Manual checklist (user)

1. Windows, release build, with a `retrieve` of some minutes: from a `.cmd` file, and in
   PowerShell with `| Out-Default`, the next line runs only afterwards and
   `%ERRORLEVEL%` / `$LASTEXITCODE` is right; Ctrl-C stops it. Double-click still opens the
   GUI.
2. With the browser open on the same folder: `query <folder>` gives the same studies, and the
   browser keeps working.
3. Against the real PACS: `query` with each filter, compared with the GUI; `retrieve` one study
   by C-GET and one by C-MOVE. C-MOVE with the browser open reports the port.
4. `deident` on a copy with several patients; open the result in the browser: one patient each,
   structures on their CT.
5. GUI after phase 1: Send, Download, Create Zip and Anonymize as before, with progress and
   cancel.

## 9. To decide

| # | Question | Proposal |
|---|---|---|
| D1 | Do commands use saved connections? `rt2seg` does not | Yes, with a notice and `--no-config` (§3.1). Without them C-MOVE and TLS need many options |
| D2 | Windows: a console launcher beside the `.exe`? | Decided: no, `rt2seg` works without one (§3.4) |
| D3 | Default identity with several patients: pseudonym or error | Pseudonym derived from the seed (§5.2) |
| D4 | Exit code 2 for undefaced heads in `full` and `research` | Yes (§5.5) |
| D5 | Where the shared script crate lives | This repository, gateway as a git dependency (§6.3). A third repository only if more projects need it |
| D6 | `modify` as its own command | Yes, in phase 5 |

## 10. Risks

- **Moving the workers** (phase 1) touches Send, Download and Anonymize. It is a move with a
  changed parameter, no new behaviour, in commits of its own before any command uses it.
- **Bulk makes mistakes bigger.** Hence `--all`, `--max-studies`, the filter check, the
  empty-output rule and no *replace the originals*.
- **Identifiable data on the way:** command lines (shell history, process list), stderr and
  `jsonl` can contain patient names. `doc/cli.md` says so, and logs at the default level name
  no patient.
- **Index writes:** a folder as source or target writes the browser's index under
  `cache_dir()`. `deident` reads and writes files directly and leaves no index.
- **Output formats are an interface** once scripts rely on them. Documents carry a version;
  `jsonl` keys are only ever added.
