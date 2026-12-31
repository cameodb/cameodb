"""Download what the books dataset is built from into a working directory.

    uv run fetch.py WORKDIR [--contact URL_OR_EMAIL]

- `pages.json`: the ids of every English Wikipedia article that uses `Infobox book`.
- `articles/NNNNN.jsonl.gz`: their wikitext, 50 articles a file.
- `items/NNNNN.jsonl.gz`: what Wikidata states of each, as ids and plain values.
- `labels/NNNNN.json.gz`: the English names of the items those statements point to.
- `ratings.txt.gz`: Open Library's ratings dump.

A file that exists is not fetched again, so an interrupted run goes on where it stopped; for new
data start with an empty directory.

Wikimedia allows a script that names a contact 200 requests a minute and any other 10
(https://www.mediawiki.org/wiki/Wikimedia_APIs/Rate_limits). `--contact` is sent in the
User-Agent; without it the run keeps to the lower limit and takes hours.
"""

import argparse
import concurrent.futures
import gzip
import json
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path
from typing import Callable

WIKIPEDIA = "https://en.wikipedia.org/w/api.php"
WIKIDATA = "https://www.wikidata.org/w/api.php"
RATINGS = "https://openlibrary.org/data/ol_dump_ratings_latest.txt.gz"
# The most ids one request may name, on both.
BATCH = 50
# Wikimedia asks for no more than three requests at once.
CONNECTIONS = 3

# Statements that point to another item, read by that item's English name.
ITEMS = {
    "author": "P50", "genre": "P136", "award": "P166", "character": "P674", "setting": "P840",
    "series": "P179", "publisher": "P123", "subject": "P921", "language": "P407", "type": "P31",
}
VALUES = {"date": "P577", "isbn13": "P212", "isbn10": "P957", "openlibrary": "P648"}


class Client:
    """Requests spaced to a rate, tried again as the server asks."""

    def __init__(self, contact: str | None):
        self.agent = f"books-dataset-bot/1.0 ({contact})" if contact else "books-dataset-bot/1.0"
        self.interval = 60 / (180 if contact else 9)
        self.lock = threading.Lock()
        self.next = 0.0

    def turn(self) -> None:
        with self.lock:
            now = time.monotonic()
            start = max(now, self.next)
            self.next = start + self.interval
        time.sleep(start - now)

    def hold(self, seconds: float) -> None:
        """Keep every request back, not only the one that was turned away."""
        with self.lock:
            self.next = max(self.next, time.monotonic() + seconds)

    def read(self, url: str) -> bytes:
        request = urllib.request.Request(url, headers={"User-Agent": self.agent, "Accept-Encoding": "gzip"})
        for attempt in range(10):
            self.turn()
            try:
                with urllib.request.urlopen(request, timeout=120) as response:
                    body = response.read()
                    return gzip.decompress(body) if response.headers.get("Content-Encoding") == "gzip" else body
            except urllib.error.HTTPError as err:
                if err.code not in (429, 500, 502, 503, 504):
                    raise
                asked = err.headers.get("Retry-After") or ""
                self.hold(max(5 * 2 ** min(attempt, 5), int(asked) if asked.isdigit() else 0))
            except (urllib.error.URLError, TimeoutError, ConnectionError, EOFError):
                self.hold(5 * 2 ** min(attempt, 5))
        raise SystemExit(f"No answer from {urllib.parse.urlsplit(url).netloc} after 10 tries; run again to go on")

    def api(self, url: str, **params) -> dict:
        """One API answer; `maxlag` has the server turn us away while its replicas are behind."""
        query = urllib.parse.urlencode({**params, "format": "json", "formatversion": 2, "maxlag": 5})
        for _ in range(20):
            answer = json.loads(self.read(f"{url}?{query}"))
            if "error" not in answer:
                return answer
            if answer["error"]["code"] not in ("maxlag", "ratelimited", "readonly"):
                raise SystemExit(f"{url} refused the request: {answer['error']}")
            self.hold(10)
        raise SystemExit(f"{url} stayed busy; run again to go on")


def write(path: Path, body: bytes) -> None:
    """Write whole or not at all: a file that exists is taken as complete."""
    partial = path.with_name(path.name + ".partial")
    partial.write_bytes(body)
    partial.rename(path)


def lines(rows: list[dict]) -> bytes:
    return gzip.compress("".join(json.dumps(row, ensure_ascii=False) + "\n" for row in rows).encode(), 6)


def list_pages(client: Client, target: Path) -> list[int]:
    if not target.exists():
        pages, more = [], {}
        while True:
            answer = client.api(
                WIKIPEDIA, action="query", list="embeddedin", eititle="Template:Infobox book",
                einamespace=0, eilimit=500, **more,
            )
            pages += [page["pageid"] for page in answer["query"]["embeddedin"]]
            if "continue" not in answer:
                break
            more = answer["continue"]
        write(target, json.dumps(sorted(set(pages))).encode())
    return json.loads(target.read_text())


def fetch_articles(client: Client, ids: list[int]) -> bytes:
    articles: dict[int, dict] = {}
    more: dict = {}
    while True:
        answer = client.api(
            WIKIPEDIA, action="query", pageids="|".join(map(str, ids)), prop="revisions|pageprops",
            rvprop="ids|timestamp|content", rvslots="main", ppprop="wikibase_item", **more,
        )
        for page in answer["query"]["pages"]:
            article = articles.setdefault(page["pageid"], {"id": page["pageid"], "title": page.get("title")})
            if "pageprops" in page:
                article["item"] = page["pageprops"].get("wikibase_item")
            if "revisions" in page:
                revision = page["revisions"][0]
                article |= {"revision": revision["revid"], "timestamp": revision["timestamp"]}
                article["text"] = revision["slots"]["main"].get("content", "")
        if "continue" not in answer:
            return lines(list(articles.values()))
        more = answer["continue"]


def statements(entity: dict, field: str, property_: str) -> list:
    """The values Wikidata itself would show first: the preferred ones, else all but the deprecated."""
    claims = [c for c in entity.get("claims", {}).get(property_, []) if c["mainsnak"]["snaktype"] == "value"]
    best = [c for c in claims if c["rank"] == "preferred"] or [c for c in claims if c["rank"] == "normal"]
    values = [c["mainsnak"]["datavalue"]["value"] for c in best]
    if field in ITEMS:
        return [value["id"] for value in values if "id" in value]
    return [{"time": v["time"], "precision": v["precision"]} for v in values] if field == "date" else values


def fetch_items(client: Client, ids: list[str]) -> bytes:
    answer = client.api(WIKIDATA, action="wbgetentities", ids="|".join(ids), props="claims", redirects="yes")
    rows = []
    for asked, entity in answer["entities"].items():
        row = {field: statements(entity, field, p) for field, p in (ITEMS | VALUES).items()}
        rows.append({"item": asked} | {field: values for field, values in row.items() if values})
    return lines(rows)


def fetch_labels(client: Client, ids: list[str]) -> bytes:
    answer = client.api(WIKIDATA, action="wbgetentities", ids="|".join(ids), props="labels", languages="en|mul")
    names = {}
    for asked, entity in answer["entities"].items():
        labels = entity.get("labels") or {}
        label = labels.get("en") or labels.get("mul")
        if label:
            names[asked] = label["value"]
    return gzip.compress(json.dumps(names, ensure_ascii=False).encode())


def stored(folder: Path) -> list[dict]:
    rows = []
    for path in sorted(folder.glob("*.jsonl.gz")):
        with gzip.open(path, "rt", encoding="utf-8") as handle:
            rows += map(json.loads, handle)
    return rows


def fetch_all(client: Client, folder: Path, ids: list, fetch: Callable[[Client, list], bytes], suffix: str) -> None:
    folder.mkdir(exist_ok=True)
    count = -(-len(ids) // BATCH)
    # Each batch takes every count-th id, so any part of the run is a fair sample of the whole.
    left = [(folder / f"{n:05}.{suffix}", ids[n::count]) for n in range(count)]
    left = [(target, batch) for target, batch in left if not target.exists()]
    print(f"{folder.name}: {len(ids):,} ids, {len(left):,} of {count:,} batches to fetch", flush=True)
    with concurrent.futures.ThreadPoolExecutor(CONNECTIONS) as pool:
        jobs = [pool.submit(lambda t, b: write(t, fetch(client, b)), target, batch) for target, batch in left]
        try:
            for done, job in enumerate(concurrent.futures.as_completed(jobs), 1):
                job.result()
                if done % 50 == 0 or done == len(jobs):
                    print(f"{folder.name}: {done:,} of {len(jobs):,}", flush=True)
        except BaseException:
            pool.shutdown(cancel_futures=True)
            raise


def fetch_ratings(target: Path) -> None:
    if not target.exists():
        write(target, Client(None).read(RATINGS))
    print("ratings: done", flush=True)


def fetch_wikimedia(contact: str | None, work: Path) -> None:
    client = Client(contact)
    pages = list_pages(client, work / "pages.json")
    fetch_all(client, work / "articles", pages, fetch_articles, "jsonl.gz")
    items = sorted({article["item"] for article in stored(work / "articles") if article.get("item")})
    fetch_all(client, work / "items", items, fetch_items, "jsonl.gz")
    named = sorted({value for row in stored(work / "items") for field in ITEMS for value in row.get(field, [])})
    fetch_all(client, work / "labels", named, fetch_labels, "json.gz")


def main() -> None:
    parser = argparse.ArgumentParser(description="Download the sources of the books dataset.")
    parser.add_argument("workdir", type=Path)
    parser.add_argument("--contact", help="URL or email sent to Wikimedia in the User-Agent")
    args = parser.parse_args()
    work = args.workdir
    work.mkdir(parents=True, exist_ok=True)

    # Another server, so neither waits for the other.
    with concurrent.futures.ThreadPoolExecutor(2) as pool:
        jobs = [pool.submit(fetch_ratings, work / "ratings.txt.gz"), pool.submit(fetch_wikimedia, args.contact, work)]
        for job in concurrent.futures.as_completed(jobs):
            job.result()


if __name__ == "__main__":
    main()
