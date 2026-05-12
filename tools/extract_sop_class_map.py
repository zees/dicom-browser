#!/usr/bin/env python3
"""
Extracts a SOP Class UID -> DICOM PS3.3 chtml URL mapping from Table B.5-1
in Part 4 of the DICOM standard, which explicitly lists every SOP class UID
together with its defining Part 3 IOD section link.

The generated file should be placed next to the dicom_browser executable.
The browser loads it at first use to power the "Lookup SOP Class" context menu.

Usage:
    python3 extract_sop_class_map.py [output_dir]

    output_dir  Directory where sop_class_map.json is written (default: current dir)
"""
import re
import sys
import json
import urllib.request
import urllib.error

PART4_B5_URL = (
    "https://dicom.nema.org/medical/dicom/current/output/chtml/part04/sect_B.5.html"
)
PART3_CHTML_BASE = (
    "https://dicom.nema.org/medical/dicom/current/output/chtml/part03"
)

# Table B.5-1 has one row per SOP class.  Each row contains the UID in a <td>
# and the Part 3 IOD link (href="../part03/sect_A.N.html") in the very next <td>,
# so a non-greedy DOTALL match finds the correct pair without crossing rows.
ROW_PATTERN = re.compile(
    r'(1\.2\.840\.10008(?:\.\d+)+).*?href="\.\./part03/(sect_A\.\d+)[^"]*"',
    re.DOTALL,
)


def fetch(url: str) -> str:
    try:
        with urllib.request.urlopen(url, timeout=60) as resp:
            return resp.read().decode("utf-8", errors="replace")
    except urllib.error.HTTPError as e:
        print(f"HTTP {e.code} fetching {url}", file=sys.stderr)
        sys.exit(1)
    except Exception as e:
        print(f"Error fetching {url}: {e}", file=sys.stderr)
        sys.exit(1)


def main():
    out_dir = sys.argv[1] if len(sys.argv) > 1 else "."

    print(f"Fetching {PART4_B5_URL} ...", flush=True)
    html = fetch(PART4_B5_URL)

    pairs = ROW_PATTERN.findall(html)
    print(f"Found {len(pairs)} UID -> section pairs", flush=True)

    mapping: dict[str, str] = {}
    for uid, sect in pairs:
        if uid not in mapping:           # keep first occurrence (shouldn't matter)
            mapping[uid] = f"{PART3_CHTML_BASE}/{sect}.html"

    out_path = f"{out_dir}/sop_class_map.json"
    with open(out_path, "w", encoding="utf-8") as f:
        json.dump(mapping, f, indent=2, sort_keys=True)

    print(f"Wrote {len(mapping)} entries to {out_path}")


if __name__ == "__main__":
    main()
