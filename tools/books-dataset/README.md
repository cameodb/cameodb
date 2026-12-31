# books-dataset: the modern books example

Builds [`examples/data/books_modern.tsv.gz`](../../examples/data), one row per book that has an
article in the English Wikipedia with an author, a publication date and a plot or content summary.
Nothing here runs at build or run time of CameoDB.

It is the successor of the CMU Book Summaries in `booksummaries.tsv`, which were taken from
Wikipedia too and end in 2013: the same id (`book_id`, the Wikipedia page id), the same first
fields under the same names, more of them, and the books since.

## Building it

```bash
cd tools/books-dataset
uv run fetch.py WORKDIR --contact https://your.site    # about 3,000 requests, half an hour or more
uv run build.py WORKDIR ../../examples/data/books_modern.tsv.gz
```

`fetch.py` goes on where it stopped, so start with an empty `WORKDIR` for new data. Wikimedia
allows a script 200 requests a minute when its User-Agent names a contact, and 10 when not; the
script keeps to either, and without `--contact` the download takes hours.

`build.py` needs no network. The same `WORKDIR` gives the same bytes. It ends with the articles it
left out and why, and how many rows hold each column.

## Where each column comes from

| Column | First | Else |
|---|---|---|
| `book_id`, `title` | the article: page id, title without a `(novel)` at its end | |
| `author`, `publication_date`, `publisher`, `language`, `isbn`, `series`, `awards` | the infobox | Wikidata |
| `genres`, `setting`, `subjects` | the infobox and Wikidata together | |
| `pages` | the infobox | |
| `characters` | Wikidata | |
| `rating`, `ratings_count` | Open Library's ratings of the work Wikidata links to | |
| `wikidata_id` | the article | |
| `summary` | the article's section on the plot, else on the content, as plain text on one line | |

An article is left out when its own infobox is not a book's, or when it lacks an author, a date or
a section of at least 200 characters that tells what the book holds. The article's introduction is
not used in its place: it speaks of the book's reception as much as of its content.

## Sources and licences

| Source | Used for | Licence |
|---|---|---|
| [English Wikipedia](https://en.wikipedia.org) | text and infoboxes | [CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0/) |
| [Wikidata](https://www.wikidata.org) | statements | CC0 1.0 |
| [Open Library ratings dump](https://openlibrary.org/developers/dumps) | mean and count of ratings | [no rights claimed](https://openlibrary.org/developers/licensing) |

The dataset is therefore under **CC BY-SA 4.0**, apart from the licence of this repository. The
authors of a row are the editors of its article: `https://en.wikipedia.org/?curid=<book_id>` opens
it, with its history. Changes made: one section kept, markup, notes, tables and images removed.
