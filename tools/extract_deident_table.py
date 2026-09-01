#!/usr/bin/env python3
"""
Extracts the de-identification action table from Table E.1-1 ("Application Level
Confidentiality Profile Attributes") in Part 15 of the DICOM standard.

Attribute keywords are joined in from Table 6-1 (the Registry of DICOM Data
Elements) in Part 6, because Table E.1-1 carries only the human-readable
attribute *name* ("Patient's Name"), not the keyword ("PatientName").

The generated CSV is checked in at src/dicomhelper/deident/part15_e1.csv and
compiled into the binary with include_str! -- unlike private_attributes.csv and
sop_class_map.json it is NOT loaded from the working directory, because an
anonymizer that silently degrades when its table is missing is a safety hazard.

Run this by hand when the standard is revised, then review the diff and run
`cargo test` -- the tests pin the rows the engine depends on.

Usage:
    python3 extract_deident_table.py [output_dir]

    output_dir  Directory where part15_e1.csv is written
                (default: src/dicomhelper/deident relative to the repo root)
"""
import os
import re
import sys
import urllib.error
import urllib.request

PART15_E_URL = (
    "https://dicom.nema.org/medical/dicom/current/output/chtml/part15/chapter_E.html"
)
PART6_CH6_URL = (
    "https://dicom.nema.org/medical/dicom/current/output/chtml/part06/chapter_6.html"
)

# Column order of Table E.1-1, after the four leading descriptive columns.
# Index is the <td> position within a row.
COL_TAG = 1
COL_BASIC = 4
# 5 = Rtn. Safe Priv. Opt. -- only ever set on the "Private Attributes"
# pseudo-row, which this generator drops; the engine removes private attributes
# in its own pipeline step and consults Table E.3-1, not this table.
COL_RTN_UIDS = 6
COL_RTN_DEV_ID = 7
COL_RTN_INST_ID = 8
COL_RTN_PAT_CHARS = 9
COL_RTN_LONG_FULL = 10
COL_RTN_LONG_MODIF = 11
COL_CLEAN_DESC = 12
# 13 = Clean Struct. Cont. Opt., 14 = Clean Graph. Opt. -- both explicit
# non-goals (see plan-33 section 1.2), so they are not emitted.

CSV_HEADER = (
    "tag;keyword;basic;rtn_dev_id;rtn_inst_id;rtn_pat_chars;"
    "rtn_long_full;rtn_long_modif;rtn_uids;clean_desc"
)

# Action codes Table E.1-1 is allowed to contain in the Basic Prof. column.
# The engine resolves the compound ones; anything else here means the standard
# grew a code we do not understand, and the generator must stop rather than
# emit a row the engine will silently ignore.
KNOWN_BASIC = {"X", "Z", "D", "U", "X/Z", "X/D", "X/Z/D", "Z/D", "X/Z/U*"}
# Option columns only ever hold "C" (clean), "K" (keep) or nothing.
KNOWN_OPTION = {"", "C", "K"}

TAG_RE = re.compile(r"\(([0-9A-Fa-fxX]{4}),([0-9A-Fa-fxX]{4})\)")
# The catch-all row for private attributes -- not a tag, and not table-driven.
PRIVATE_ROW = "gggg"

# Table E.1-1 references a few attributes that PS3.6 Table 6-1 does not list,
# because they are registered in other tables: command set elements in PS3.7,
# file meta in PS3.6 Table 7-1, DICOMDIR in PS3.6 Table 8-1, and repeating
# groups only as a range. Deriving these from the attribute name is right for
# all but one -- "Referenced SOP Instance UID in File" keeps a capital I in the
# keyword -- so they are pinned here instead of guessed.
KEYWORD_OVERRIDES = {
    "(0000,1000)": "AffectedSOPInstanceUID",
    "(0000,1001)": "RequestedSOPInstanceUID",
    "(0002,0003)": "MediaStorageSOPInstanceUID",
    "(0004,1511)": "ReferencedSOPInstanceUIDInFile",
    "(50xx,xxxx)": "CurveData",
}


def fetch(url: str) -> str:
    print(f"Fetching {url} ...", flush=True)
    try:
        with urllib.request.urlopen(url, timeout=120) as resp:
            return resp.read().decode("utf-8", errors="replace")
    except urllib.error.HTTPError as e:
        print(f"HTTP {e.code} fetching {url}", file=sys.stderr)
        sys.exit(1)
    except Exception as e:
        print(f"Error fetching {url}: {e}", file=sys.stderr)
        sys.exit(1)


def table_rows(html: str, anchor_id: str) -> list[list[str]]:
    """Return the <td> texts of every row of the table with the given anchor."""
    start = html.find(f'id="{anchor_id}"')
    if start < 0:
        print(f"Anchor {anchor_id} not found -- the page layout changed.",
              file=sys.stderr)
        sys.exit(1)
    seg = html[start:]
    body = seg[seg.find("</thead>"):]
    rows = []
    for raw in re.findall(r"<tr[^>]*>(.*?)</tr>", body, re.DOTALL):
        cells = []
        for td in re.findall(r"<td[^>]*>(.*?)</td>", raw, re.DOTALL):
            text = re.sub(r"<[^>]+>", "", td)
            # Non-breaking spaces pad the cells; zero-width spaces are inserted
            # into keywords so the browser can wrap them.
            text = text.replace("\xa0", " ").replace("&nbsp;", " ")
            text = text.replace("​", "")
            cells.append(" ".join(text.split()))
        rows.append(cells)
    return rows


def normalize_tag(raw: str) -> str | None:
    """`(0008,0050)` / `(60xx,4000)` -> canonical upper-hex with lowercase masks."""
    m = TAG_RE.fullmatch(raw)
    if not m:
        return None
    group, element = m.group(1), m.group(2)
    canon = "".join(c.lower() if c in "xX" else c.upper() for c in group + element)
    return f"({canon[:4]},{canon[4:]})"


def keyword_from_name(name: str) -> str:
    """Fallback keyword: the attribute name with everything non-alphanumeric
    dropped. Correct for the handful of tags Table 6-1 does not list (command
    set, file meta, DICOMDIR and repeating-group entries live in other tables)."""
    return re.sub(r"[^0-9A-Za-z]", "", name)


def load_keywords(html: str) -> dict[str, str]:
    """tag -> keyword, from PS3.6 Table 6-1."""
    keywords = {}
    for cells in table_rows(html, "table_6-1"):
        if len(cells) < 3:
            continue
        tag = normalize_tag(cells[0])
        if tag and tag not in keywords:
            keywords[tag] = cells[2]
    return keywords


def main() -> None:
    if len(sys.argv) > 1:
        out_dir = sys.argv[1]
    else:
        here = os.path.dirname(os.path.abspath(__file__))
        out_dir = os.path.join(here, os.pardir, "src", "dicomhelper", "deident")

    keywords = load_keywords(fetch(PART6_CH6_URL))
    print(f"  {len(keywords)} keywords from PS3.6 Table 6-1", flush=True)

    rows = table_rows(fetch(PART15_E_URL), "table_E.1-1")

    out: list[str] = []
    seen: set[str] = set()
    derived: list[str] = []
    skipped_private = False

    for cells in rows:
        # Navigation and caption rows do not have the full column count.
        if len(cells) != 15:
            continue
        raw_tag = cells[COL_TAG]
        if PRIVATE_ROW in raw_tag:
            skipped_private = True
            continue
        tag = normalize_tag(raw_tag)
        if tag is None:
            print(f"Unparsable tag {raw_tag!r} -- aborting.", file=sys.stderr)
            sys.exit(1)
        if tag in seen:
            print(f"Duplicate tag {tag} -- aborting.", file=sys.stderr)
            sys.exit(1)
        seen.add(tag)

        basic = cells[COL_BASIC]
        if basic not in KNOWN_BASIC:
            print(f"Unknown action {basic!r} for {tag} -- aborting.",
                  file=sys.stderr)
            sys.exit(1)
        options = [
            cells[COL_RTN_DEV_ID],
            cells[COL_RTN_INST_ID],
            cells[COL_RTN_PAT_CHARS],
            cells[COL_RTN_LONG_FULL],
            cells[COL_RTN_LONG_MODIF],
            cells[COL_RTN_UIDS],
            cells[COL_CLEAN_DESC],
        ]
        for opt in options:
            if opt not in KNOWN_OPTION:
                print(f"Unknown option value {opt!r} for {tag} -- aborting.",
                      file=sys.stderr)
                sys.exit(1)

        keyword = keywords.get(tag) or KEYWORD_OVERRIDES.get(tag)
        if not keyword:
            keyword = keyword_from_name(cells[0])
            derived.append(f"{tag} {keyword}  (from name {cells[0]!r})")

        out.append(";".join([tag, keyword, basic, *options]))

    if not skipped_private:
        print("The 'Private Attributes' catch-all row is gone from Table E.1-1 "
              "-- check that private removal is still covered.", file=sys.stderr)

    out.sort()

    os.makedirs(out_dir, exist_ok=True)
    dest = os.path.join(out_dir, "part15_e1.csv")
    with open(dest, "w", encoding="utf-8", newline="\n") as f:
        f.write("# Generated by tools/extract_deident_table.py from DICOM PS3.15\n")
        f.write("# Table E.1-1. Do not edit by hand -- re-run the generator.\n")
        f.write(CSV_HEADER + "\n")
        for line in out:
            f.write(line + "\n")

    print(f"\nWrote {len(out)} rows to {dest}")
    if derived:
        print(f"  {len(derived)} keyword(s) derived from the attribute name "
              f"(not in PS3.6 Table 6-1):")
        for d in derived:
            print(f"    {d}")


if __name__ == "__main__":
    main()
