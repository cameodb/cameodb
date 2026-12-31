"""Build the books dataset from what `fetch.py` downloaded.

    uv run build.py WORKDIR OUTPUT.tsv.gz

One row per book that has an author, a publication date and a summary. The infobox of the article
comes first; Wikidata fills what it leaves out and adds genres, settings and subjects. The run
ends with how many articles were left out and why, and how many rows hold each column.
"""

import collections
import concurrent.futures
import csv
import datetime
import gzip
import html
import io
import json
import re
import sys
from pathlib import Path

import mwparserfromhell
from mwparserfromhell.nodes import Comment, ExternalLink, Heading, HTMLEntity, Tag, Template, Text, Wikilink

COLUMNS = [
    "book_id.text", "title.text", "author.text", "publication_date.date", "genres.text", "publisher.text",
    "language.string", "pages.u64", "isbn.string", "series.text", "setting.text", "subjects.text",
    "characters.text", "awards.text", "rating.f64", "ratings_count.u64", "wikidata_id.string", "summary.text",
]
SUMMARY_MIN = 200
MONTHS = "january february march april may june july august september october november december".split()
MONTH = "(" + "|".join(f"{m[:3]}(?:{m[3:]})?" if m[3:] else m for m in MONTHS) + r"|sept)\.?"

BOOK = re.compile(r"infobox *(book|novel|short story collection|nonfiction book)$", re.I)
# Headings a summary stands under, the best first.
PLOT = re.compile(r"\b(plot|synopsis|summary|premise|storyline|story|narrative)\b", re.I)
CONTENT = re.compile(r"\b(contents?|overview|outline|argument|description|abstract|topics)\b", re.I)
NOT_SUMMARY = re.compile(r"\b(history|background to|adaptation|reception|critic|publication|editions?|stories|analysis)\b", re.I)

# Templates that only dress up their text, by the argument that holds it; the lists, all of whose
# arguments are values; and those that stand for a character.
WRAPPERS = {
    "nowrap": 1, "nobr": 1, "nobold": 1, "small": 1, "smaller": 1, "big": 1, "center": 1, "lang": 2, "langx": 2,
    "transliteration": -1, "transl": -1, "translit": -1, "ill": 1, "interlanguage link": 1, "sortname": 0,
    "quote": 1, "blockquote": 1, "cquote": 1, "quotation": 1, "abbr": 1, "tooltip": 1, "not a typo": 1, "sic": 1,
    "em": 1, "strong": 1, "linktext": 1, "noitalic": 1, "nihongo": 1, "as written": 1, "proper name": 1,
    "flatlist": 1, "plainlist": 1, "plain list": 1, "flat list": 1, "isbn": 1, "isbnt": 1, "circa": 1, "c.": 1,
}
LISTS = {"ubl", "unbulleted list", "hlist", "plainlist", "flatlist", "ublist", "bulleted list", "cslist", "collapsible list", "ubt"}
SIGNS = {
    "!": "|", "'": "'", "'s": "'s", "snd": " – ", "spnd": " – ", "spaced ndash": " – ", "ndash": "–", "mdash": "—",
    "em dash": "—", "en dash": "–", "spaced en dash": " – ", "spaced mdash": " — ", "nbsp": " ", "space": " ",
    "-": "\n", "break": "\n", "br": "\n", "ellipsis": "…", "`": "'", "' \"": "'\"", "\" '": "\"'",
}
DATES = {"start date", "startdate", "start date and age", "published date", "film date", "release date", "publication date", "date", "dts"}
DROPPED_TAGS = {"ref", "gallery", "table", "math", "timeline", "imagemap", "references", "score", "syntaxhighlight", "s", "del"}


def plain(code, prose: bool = False) -> str:
    """The text a reader would see, with a line break between the values of a list."""
    out = []
    for node in code.nodes:
        if isinstance(node, Text):
            out.append(str(node))
        elif isinstance(node, HTMLEntity):
            out.append(html.unescape(str(node)))
        elif isinstance(node, Wikilink):
            target = str(node.title).strip()
            if re.match(r":?(file|image|category|media)\s*:", target, re.I) or re.match(r"[a-z-]{2,12}:[^ ]", target):
                continue
            out.append(plain(node.text, prose) if node.text else re.sub(r"^:|#.*", "", target))
        elif isinstance(node, ExternalLink):
            out.append(plain(node.title, prose) if node.title else "")
        elif isinstance(node, Tag):
            name = str(node.tag).strip().lower()
            if name == "br":
                out.append("\n")
            elif name in ("li", "dt", "dd"):
                out.append("\n" + ("* " if node.wiki_markup else ""))
                out.append(plain(node.contents, prose) if node.contents else "")
            elif name not in DROPPED_TAGS and node.contents:
                out.append(plain(node.contents, prose))
        elif isinstance(node, Template):
            out.append(template(node, prose))
        elif isinstance(node, Heading):
            out.append("\n")
    return "".join(out)


def template_name(node: Template) -> str:
    """Its name; many articles keep a comment for editors right after it."""
    return re.sub(r"<!--.*?-->", "", str(node.name), flags=re.S).strip().lower().replace("_", " ")


def template(node: Template, prose: bool) -> str:
    name = template_name(node)
    values = [plain(p.value, prose) for p in node.params if not p.showkey]
    if name in SIGNS:
        return SIGNS[name]
    if name in DATES:
        parts = [v.strip() for v in values if v.strip()]
        numbers = []
        for part in parts[:3]:
            if not part.isdigit():
                break
            numbers.append(part.zfill(2))
        return "-".join(numbers) if numbers else " ".join(parts[:1])
    if name in LISTS:
        return "\n" + "\n".join(values) + "\n"
    if name == "sortname":
        return " ".join(values[:2])
    if name.startswith("lang-") and values:
        return values[0]
    if name in WRAPPERS and values:
        position = WRAPPERS[name]
        return values[min(position - 1, len(values) - 1)] if position > 0 else values[-1]
    return ""


def tidy(text: str) -> str:
    text = re.sub(r"'{2,}", "", html.unescape(text))
    text = re.sub(r"\[\[(?:[^|\[\]]*\|)?([^\[\]]*)\]\]", r"\1", text)  # a link the parser could not read
    text = re.sub(r"<!--.*?-->|</?(?:ref|br|li)\b[^<>]*>?|\}\}|\[\[|\]\]|\{\{!\}\}", " ", text)  # and what it left of broken markup
    text = re.sub(r"[\s\u200b\u200e\u200f\ufeff]+", " ", text)
    return re.sub(r" ,", ",", text).strip(" \t\n,;·•*|")


def values(text: str, separators: str = r"[\n;•·]") -> list[str]:
    """The values of a list field, each once whatever its case."""
    # A comma or a slash inside parentheses belongs to the value.
    text = re.sub(r"\([^()]*\)", lambda m: re.sub(r"[,;/\n]", " ", m[0]), text)
    found = {}
    for part in re.split(separators, text):
        part = tidy(re.sub(r"^\s*[*#:]+", "", part))
        # What ends in a colon is the label of the values after it.
        if part and re.search(r"\w", part) and len(part) <= 150 and not part.endswith(":"):
            found.setdefault(part.casefold(), part)
    return list(found.values())


def merged(*lists: list[str]) -> list[str]:
    found = {}
    for value in (v for items in lists for v in items):
        found.setdefault(value.casefold(), value)
    return list(found.values())


def capital(value: str) -> str:
    return value[:1].upper() + value[1:]


def date_of(text: str) -> str | None:
    """The first date in an infobox field, as `YYYY`, `YYYY-MM` or `YYYY-MM-DD`."""
    text = tidy(text)
    year = r"(1\d{3}|20\d{2}|[5-9]\d{2})"
    readings = []
    for pattern, order in (
        (rf"\b(\d{{4}})-(\d{{2}})-(\d{{2}})\b", "ymd"),
        (rf"\b(\d{{1,2}})(?:st|nd|rd|th)?\s+{MONTH},?\s+{year}\b", "dmy"),
        (rf"\b{MONTH}\s+(\d{{1,2}})(?:st|nd|rd|th)?,?\s+{year}\b", "mdy"),
        (rf"\b(\d{{4}})-(\d{{2}})\b(?!-)", "ym"),
        (rf"\b{MONTH},?\s+(?:of\s+)?{year}\b", "my"),
        (rf"(?<![\d–-]){year}(?![\ds])(?!\s*(?:BC|BCE|AH|pages|pp)\b)", "y"),
    ):
        if match := re.search(pattern, text, re.I):
            readings.append((match.start(), -len(order), dict(zip(order, match.groups()))))
    for _, _, parts in sorted(readings, key=lambda reading: reading[:2]):
        month, day = parts.get("m"), parts.get("d")
        if month and not month.isdigit():
            month = next(n for n, name in enumerate(MONTHS, 1) if name.startswith(month.lower()[:3]))
        out = parts["y"].zfill(4)
        if month:
            if not 1 <= int(month) <= 12:
                continue
            out += f"-{int(month):02}"
        if day:
            try:
                out = datetime.date(int(parts["y"]), int(month), int(day)).isoformat()
            except ValueError:
                pass  # no such day: the month still stands
        return out
    return None


def wikidata_date(dates: list[dict]) -> str | None:
    """The earliest date stated, as far as it is stated: 9 is a year, 10 a month, 11 a day."""
    found = [d["time"][1:][: {9: 4, 10: 7, 11: 10}[d["precision"]]] for d in dates if d["time"][0] == "+" and d["precision"] in (9, 10, 11)]
    return min(found, default=None)


def isbn_of(texts: list[str]) -> str | None:
    """The first valid ISBN, as its 13 digits."""
    for text in texts:
        for match in re.finditer(r"(?<![\d-])(?:97[89][- ]?)?\d[- ]?(?:\d[- ]?){8}[\dXx](?![\d])", text):
            digits = re.sub(r"[^\dXx]", "", match[0]).upper()
            if len(digits) == 10:
                if sum((10 - n) * (10 if d == "X" else int(d)) for n, d in enumerate(digits)) % 11:
                    continue
                digits = "978" + digits[:9]
                digits += str(-sum(int(d) * (3 if n % 2 else 1) for n, d in enumerate(digits)) % 10)
            if len(digits) == 13 and digits.isdigit() and not sum(int(d) * (3 if n % 2 else 1) for n, d in enumerate(digits)) % 10:
                return digits
    return None


def pages_of(text: str) -> int | None:
    numbers = [int(n.replace(",", "")) for n in re.findall(r"(?<![\d.])\d{1,2},\d{3}(?!\d)|(?<![\d,.])\d{1,5}(?!\d)", tidy(text))]
    return next((n for n in numbers if 10 <= n <= 20000), None)


def summary_of(code) -> str | None:
    """The text of the section that tells what the book holds, on one line."""
    ranked = []
    for order, section in enumerate(code.get_sections(levels=[2], include_lead=False)):
        heading = section.filter_headings()[0]
        title = tidy(plain(heading.title))
        if NOT_SUMMARY.search(title):
            continue
        rank = 0 if PLOT.search(title) else 1 if CONTENT.search(title) else None
        if rank is None:
            continue
        text = re.sub(r"\{\|.*?\|\}", "", plain(section, prose=True), flags=re.S)
        # A list of chapters or stories alone is no summary.
        listed = sum(len(line) for line in text.split("\n") if re.match(r"\s*([*#:;]|\d+\.)", line))
        told = len(text) - listed
        text = re.sub(r"\s+([,.;:!?)])", r"\1", tidy(re.sub(r"\n\s*[*#:;]+", "\n", text)))
        text = re.sub(r"\(\s*[,;]?\s*\)", "", text)
        if told >= max(SUMMARY_MIN, listed if rank else 0) and len(text) >= SUMMARY_MIN:
            ranked.append((rank, order, text))
    return min(ranked)[2] if ranked else None


def read_article(article: dict) -> tuple[str | None, dict]:
    """Why an article is no row, or `None` and what it says."""
    code = mwparserfromhell.parse(article.get("text") or "", skip_style_tags=True)
    boxes = [t for t in code.filter_templates() if template_name(t).startswith("infobox")]
    if not boxes or not BOOK.match(template_name(boxes[0])):
        return "about something else, with a book's infobox further down", {}
    box = {}
    for param in boxes[0].params:
        text = plain(param.value)
        if tidy(text):
            box[str(param.name).strip().lower().replace(" ", "_")] = text

    def field(*names: str) -> str:
        return next((box[name] for name in names if name in box), "")

    date = date_of(field("release_date", "pub_date", "publication_date", "published"))
    if date and int(date[:4]) > int(article["timestamp"][:4]) + 1:
        date = None  # a year of another calendar

    summary = summary_of(code)
    if not summary:
        return "no summary", {}
    language = values(field("language"), r"[\n;,/•·]")
    # Not at commas: "Little, Brown and Company" is one house.
    publishers = values(field("publisher", "publisher_original"), r"[\n;/•·]")
    return None, {
        "book_id": str(article["id"]),
        "wikidata_id": article.get("item"),
        "title": re.sub(r"\s+\([^()]*\)$", "", article["title"]),
        "authors": values(re.sub(r"\((?!and\b)[^()]*\)", "", field("author", "authors"))),
        "publication_date": date,
        "genres": [capital(g) for g in values(field("genre", "genres"), r"[\n;,/•·]")],
        "publisher": tidy(re.sub(r"\([^()]*\)|^\d{4}\s*[:–-]|,?\s*\d{4}$", "", publishers[0])) if publishers else None,
        "language": re.sub(r"\s+language$|\s*\(.*", "", language[0], flags=re.I) if language else None,
        "pages": pages_of(field("pages")),
        "isbn": isbn_of([field("isbn")]),
        "series": next(iter(values(re.sub(r"\s*\([^()]*\bseries\)|,?\s*#\s*\d+", "", field("series"), flags=re.I))), None),
        "setting": values(field("set_in")),
        "subjects": [capital(s) for s in values(field("subject", "subjects"), r"[\n;,•·]")],
        "awards": values(field("awards", "award")),
        "summary": summary,
    }


def read_file(path: Path) -> list[tuple[str | None, dict]]:
    with gzip.open(path, "rt", encoding="utf-8") as handle:
        return [read_article(json.loads(line)) for line in handle]


def read_wikidata(work: Path) -> dict[str, dict]:
    names = {}
    for path in sorted((work / "labels").glob("*.json.gz")):
        names |= json.loads(gzip.decompress(path.read_bytes()))
    items = {}
    for path in sorted((work / "items").glob("*.jsonl.gz")):
        for line in gzip.decompress(path.read_bytes()).decode().splitlines():
            row = json.loads(line)
            items[row["item"]] = {
                field: [names[v] for v in found if v in names] if field not in ("date", "isbn13", "isbn10", "openlibrary") else found
                for field, found in row.items() if field != "item"
            }
    return items


def read_ratings(path: Path) -> dict[str, tuple[int, int]]:
    """Per Open Library work, how many ratings it has and their sum."""
    ratings: dict[str, tuple[int, int]] = collections.defaultdict(lambda: (0, 0))
    if path.exists():
        with gzip.open(path, "rt", encoding="utf-8") as handle:
            for line in handle:
                work, _, stars, *_ = line.split("\t")
                count, total = ratings[work.rsplit("/", 1)[-1]]
                ratings[work.rsplit("/", 1)[-1]] = (count + 1, total + int(stars))
    return ratings


def complete(book: dict, item: dict, ratings: dict) -> str | None:
    """Fill a book from Wikidata and Open Library, or say what it still lacks."""
    book["authors"] = book["authors"] or item.get("author", [])
    book["publication_date"] = book["publication_date"] or wikidata_date(item.get("date", []))
    if not book["authors"]:
        return "no author"
    if not book["publication_date"]:
        return "no publication date"
    book["genres"] = merged(book["genres"], [capital(g) for g in item.get("genre", [])])
    book["publisher"] = book["publisher"] or next(iter(item.get("publisher", [])), None)
    book["language"] = book["language"] or next(iter(item.get("language", [])), None)
    book["isbn"] = book["isbn"] or isbn_of(item.get("isbn13", []) + item.get("isbn10", []))
    book["series"] = book["series"] or next(iter(item.get("series", [])), None)
    book["setting"] = merged(book["setting"], item.get("setting", []))
    book["subjects"] = merged(book["subjects"], [capital(s) for s in item.get("subject", [])])
    book["awards"] = book["awards"] or item.get("award", [])
    book["characters"] = item.get("character", [])
    count, total = map(sum, zip((0, 0), *(ratings[w] for w in set(item.get("openlibrary", [])) if w in ratings)))
    if count:
        book |= {"rating": round(total / count, 2), "ratings_count": count}
    return None


def cell(book: dict, column: str) -> str:
    if column == "author":
        return ", ".join(book["authors"])
    value = book.get(column)
    if isinstance(value, list):
        return json.dumps(value, ensure_ascii=False) if value else ""
    return "" if value is None else str(value)


def main() -> None:
    work, target = Path(sys.argv[1]), Path(sys.argv[2])
    items, ratings = read_wikidata(work), read_ratings(work / "ratings.txt.gz")
    left_out: collections.Counter = collections.Counter()
    books = []
    with concurrent.futures.ProcessPoolExecutor() as pool:
        for rows in pool.map(read_file, sorted((work / "articles").glob("*.jsonl.gz"))):
            for reason, book in rows:
                reason = reason or complete(book, items.get(book["wikidata_id"], {}), ratings)
                if reason:
                    left_out[reason] += 1
                else:
                    books.append(book)
    books.sort(key=lambda book: int(book["book_id"]))

    names = [column.split(".")[0] for column in COLUMNS]
    filled: collections.Counter = collections.Counter()
    text = io.StringIO()
    writer = csv.writer(text, delimiter="\t", lineterminator="\n")
    writer.writerow(COLUMNS)
    for book in books:
        row = [cell(book, name) for name in names]
        filled.update(name for name, value in zip(names, row) if value)
        writer.writerow(row)
    # No time stamp in the archive: the same sources give the same bytes.
    raw = text.getvalue().encode()
    target.write_bytes(gzip.compress(raw, 9, mtime=0))

    print(f"{len(books):,} books, {len(raw) / 1e6:.1f} MB, {target.stat().st_size / 1e6:.1f} MB compressed")
    for reason, count in left_out.most_common():
        print(f"  {count:,} articles left out: {reason}")
    for name in names:
        print(f"  {name:18}{filled[name]:>8,}{filled[name] / max(1, len(books)):>7.0%}")


if __name__ == "__main__":
    main()
