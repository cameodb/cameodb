#!/usr/bin/env python3
"""Load the modern books set into CameoDB, with a schema that says what each field holds.

The same file loads with no code at all, lists included:

    cameodb client data load books_modern examples/data/books_modern.tsv.gz

This script declares the schema by hand instead: a description on every field that needs one,
which is what an agent reads over MCP before it writes a query, and columns to sort on.

The source is a compressed tab-separated file with a typed header. A cell of several values holds
a JSON list. It is built by `tools/books-dataset` from Wikipedia, Wikidata and Open Library.
"""

import csv
import gzip
import json
import sys
from pathlib import Path
from typing import Any, Dict, Optional

from ingest_books import before_indexed_range
from loader import BatchLoader, arguments, declare_schema, describe_cluster

DEFAULT_INDEX = "books_modern"
DEFAULT_DATA = Path("examples/data/books_modern.tsv.gz")
DEFAULT_BATCH_SIZE = 2000

LISTS = {"genres", "setting", "subjects", "characters", "awards"}
NUMBERS = {"pages": int, "ratings_count": int, "rating": float}

# `book_id` makes the id and is kept as a shadow field: found by `book_id:620`, stored once in
# the document key rather than indexed twice.
SCHEMA: Dict[str, Any] = {
    "description": (
        "Books with an article in the English Wikipedia, old and new: one document per book, with "
        "its plot or content summary. Every book has title, author, publication_date and summary; "
        "the other fields are filled where the sources state them."
    ),
    "id_fields": ["book_id"],
    "fields": {
        "book_id": {"field_type": "text", "indexed": False, "is_shadow": True},
        "title": {"field_type": "text"},
        "author": {"field_type": "text", "description": "All authors in one value, separated by commas."},
        "publication_date": {
            "field_type": "date",
            "fast": True,
            "description": "First publication, for most books: a year, a year and month, or a full date.",
        },
        "genres": {"field_type": "text", "description": "Genre names, one value each, e.g. Science fiction."},
        "publisher": {"field_type": "text", "description": "Publisher, of the first edition for most books."},
        "language": {"field_type": "string", "description": "Original language, e.g. English, French."},
        "pages": {"field_type": "u64", "fast": True},
        "isbn": {"field_type": "string", "description": "ISBN-13, digits only, e.g. 9781546171461."},
        "series": {"field_type": "text", "description": "The series the book belongs to."},
        "setting": {"field_type": "text", "description": "Places the book is set in, one value each."},
        "subjects": {"field_type": "text", "description": "What the book is about, one value each; mostly non-fiction."},
        "characters": {"field_type": "text", "description": "Character names, one value each; few books have them."},
        "awards": {"field_type": "text", "description": "Awards and honours, one value each."},
        "rating": {
            "field_type": "f64",
            "fast": True,
            "description": "Mean of the Open Library readers' ratings, 1 to 5; read it with ratings_count.",
        },
        "ratings_count": {"field_type": "u64", "fast": True, "description": "How many ratings the mean is of."},
        "wikidata_id": {"field_type": "string", "description": "Wikidata item, e.g. Q1396889."},
        "summary": {"field_type": "text", "description": "The plot, or the content of a non-fiction book."},
    },
}


def build_payload(row: Dict[str, str]) -> Optional[Dict[str, Any]]:
    """One book as a bulk payload, or `None` for a row with no id. Empty cells are left out."""
    doc: Dict[str, Any] = {}
    for name, cell in row.items():
        if cell:
            doc[name] = json.loads(cell) if name in LISTS else NUMBERS.get(name, str)(cell)
    book_id = doc.get("book_id")
    return {"id": book_id, "routing_key": book_id, "doc": doc} if book_id else None


def main() -> None:
    args = arguments("Load the modern books set into CameoDB.", DEFAULT_INDEX, DEFAULT_DATA, DEFAULT_BATCH_SIZE)
    if not args.data.exists():
        raise SystemExit(f"Data file not found: {args.data}")

    if args.dry_run:
        print(json.dumps(SCHEMA, indent=2))
    else:
        describe_cluster(args.base_url)
        declare_schema(args.base_url, args.index, SCHEMA)

    loader = BatchLoader(args.base_url, args.index, args.batch_size, args.max_batch_mb, args.dry_run)
    skipped = 0
    early_dates = 0
    # Summaries are long; the default field size limit would refuse some of them.
    csv.field_size_limit(sys.maxsize)
    with gzip.open(args.data, "rt", newline="", encoding="utf-8") as handle:
        rows = csv.reader(handle, delimiter="\t")
        # The header types its columns (`pages.u64`); the names are what precede the dot.
        header = [name.split(".")[0] for name in next(rows)]
        for values in rows:
            payload = build_payload(dict(zip(header, values)))
            if payload is None:
                skipped += 1
                continue
            early_dates += before_indexed_range(payload["doc"].get("publication_date", ""))
            loader.add(payload)

    loader.finish(args.index)
    if skipped:
        print(f"  {skipped:,} rows had no book_id and were skipped.")
    if early_dates:
        print(
            f"  {early_dates:,} books are dated before 1677-09-21: stored as written, but searched "
            f"and sorted as that date."
        )
    loader.exit_if_refused()


if __name__ == "__main__":
    main()
