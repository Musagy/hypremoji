#!/usr/bin/env python3
"""Regenerate assets/list.min.json and assets/categories.min.json.

Each emoji entry gets a "keywords": [...] field holding its OpenMoji
search tags. Names, codes, and categories come from chalda-pnuzig/
emojis.json (dist/list.min.json, dist/categories.min.json, ISC license;
the @-header fields are preserved). Keywords come from OpenMoji
(hfg-gmuend/openmoji) `tags` + `openmoji_tags` (CC BY-SA 4.0).

Run this after updating the chalda data to a newer Unicode version:

    python3 tools/generate_emoji_data.py

Exits non-zero and writes nothing if any emoji has no OpenMoji row or
ends up with empty keywords.

    python3 tools/generate_emoji_data.py --check-only

validates the shipped files without network access.
"""
import argparse
import io
import json
import sys
import urllib.request
from pathlib import Path

CHALDA = "https://raw.githubusercontent.com/chalda-pnuzig/emojis.json/master/dist/{name}"
OPENMOJI_JSON = "https://raw.githubusercontent.com/hfg-gmuend/openmoji/master/data/openmoji.json"

ROOT = Path(__file__).resolve().parent.parent
ASSETS = ROOT / "assets"


def fetch_text(url: str) -> str:
    print(f"downloading {url}", file=sys.stderr)
    with urllib.request.urlopen(url) as resp:  # noqa: S310 - fixed upstream URLs only
        return resp.read().decode("utf-8")


def load_json(source: str):
    return json.loads(fetch_text(source))


def norm_emoji(s: str) -> str:
    """FE0F-insensitive join key: chalda and OpenMoji disagree on U+FE0F."""
    return s.replace("\ufe0f", "")


def parse_tags(raw: str) -> list[str]:
    return [t.strip().lower() for t in (raw or "").split(",") if t.strip()]


def keywords_for(row: dict) -> list[str]:
    """OpenMoji tags + openmoji_tags, deduped, order-stable (tags first)."""
    seen: set[str] = set()
    out: list[str] = []
    for kw in parse_tags(row.get("tags", "")) + parse_tags(row.get("openmoji_tags", "")):
        if kw not in seen:
            seen.add(kw)
            out.append(kw)
    return out


def with_keywords(entry: dict, keywords: list[str]) -> dict:
    """Same entry, keywords inserted after name (stable, readable diffs)."""
    out: dict = {}
    for k, v in entry.items():
        out[k] = v
        if k == "name":
            out["keywords"] = keywords
    if "keywords" not in out:
        out["keywords"] = keywords
    return out


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--openmoji", type=Path, default=None,
                    help="local openmoji.json instead of downloading")
    ap.add_argument("--chalda-list", type=Path, default=None,
                    help="local chalda dist/list.min.json instead of downloading")
    ap.add_argument("--check-only", action="store_true",
                    help="validate current assets/ instead of regenerating")
    args = ap.parse_args()

    if args.check_only:
        return check_only()

    list_data = json.loads(args.chalda_list.read_text(encoding="utf-8")) if args.chalda_list else load_json(CHALDA.format(name="list.min.json"))
    openmoji = json.loads(args.openmoji.read_text(encoding="utf-8")) if args.openmoji else load_json(OPENMOJI_JSON)

    by_key = {}
    dupes = []
    for row in openmoji:
        key = norm_emoji(row["emoji"])
        if key in by_key:
            dupes.append(key)
        by_key[key] = row
    if dupes:
        print(f"warning: {len(dupes)} duplicate OpenMoji keys, last row wins: {dupes[:5]}", file=sys.stderr)

    missing: list[str] = []
    empty: list[str] = []
    new_emojis = []
    for e in list_data["emojis"]:
        row = by_key.get(norm_emoji(e["emoji"]))
        if row is None:
            missing.append(f"{e['emoji']} ({e['name']})")
            continue
        kws = keywords_for(row)
        if not kws:
            empty.append(f"{e['emoji']} ({e['name']})")
        new_emojis.append(with_keywords(e, kws))

    if missing:
        print(f"ERROR: {len(missing)} emojis have no OpenMoji row:\n  " + "\n  ".join(missing[:20]), file=sys.stderr)
        return 1
    if empty:
        print(f"ERROR: {len(empty)} emojis have empty keywords:\n  " + "\n  ".join(empty[:20]), file=sys.stderr)
        return 1

    list_data["emojis"] = new_emojis
    list_payload = json.dumps(list_data, ensure_ascii=False, separators=(",", ":")) + "\n"

    # Apply the same keyword join to categories.min.json so both shipped
    # files carry identical entries.
    cat_data = load_json(CHALDA.format(name="categories.min.json"))
    cat_missing = []
    for subs in cat_data["emojis"].values():
        for items in subs.values():
            new_items = []
            for it in items:
                row = by_key.get(norm_emoji(it["emoji"]))
                if row is None:
                    cat_missing.append(it["emoji"])
                    new_items.append(it)
                else:
                    new_items.append(with_keywords(it, keywords_for(row)))
            items[:] = new_items
    if cat_missing:
        print(f"ERROR: {len(cat_missing)} category emojis have no OpenMoji row", file=sys.stderr)
        return 1
    cat_payload = json.dumps(cat_data, ensure_ascii=False, separators=(",", ":")) + "\n"

    for name, payload in [("list.min.json", list_payload), ("categories.min.json", cat_payload)]:
        path = ASSETS / name
        path.write_text(payload, encoding="utf-8")
        print(f"wrote {path}: {len(payload)} bytes", file=sys.stderr)

    print(f"OK: {len(new_emojis)} emojis, all with keywords "
          f"(chalda @version {list_data.get('@version')})", file=sys.stderr)
    return 0


def check_only() -> int:
    """Validate the shipped data files without network access.

    Every emoji must have non-empty keywords, and the keyword lists must
    include the expected synonyms for a few representative emojis.
    """
    path = ASSETS / "list.min.json"
    data = json.loads(path.read_text(encoding="utf-8"))
    bad = [e["name"] for e in data["emojis"] if not e.get("keywords")]
    if bad:
        print(f"ERROR: {len(bad)} emojis without keywords in {path}: {bad[:10]}", file=sys.stderr)
        return 1
    by_emoji = {e["emoji"]: e for e in data["emojis"]}
    for emoji, needle in [("😢", "sad"), ("😭", "sad"), ("🙂", "happy"), ("😍", "love")]:
        entry = by_emoji.get(emoji)
        if entry is None or needle not in entry.get("keywords", []):
            print(f"ERROR: {emoji} missing keyword '{needle}': {entry}", file=sys.stderr)
            return 1
    print(f"OK: {len(data['emojis'])} emojis, all with keywords", file=sys.stderr)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
