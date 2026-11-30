"""The two models, cached for the review scripts: set HR_LEXICON_EXTRACT to the extract's path.
The cache (review/out/models.json.gz) is rebuilt when overrides.tsv or the model code changes.

The cache is plain data — each model's lexicon, counts and guesser rules as JSON — so reading it
runs no code, whoever wrote the file; a pickle would run whatever it was made to."""
import gzip, json, os, sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, '..'))
import lexicon
from guesser import Guesser
from lexicon import fold  # noqa: F401  (re-exported for the scripts)

# Bumped when the cached shape changes, so an older cache is rebuilt rather than misread.
CACHE_VERSION = 1


def to_data(model):
    g = model.guesser
    return {'lex': model.lex, 'count': model.count,
            'guesser': {'min_support': g.min_support, 'max_ctx': g.max_ctx,
                        'best': {ctx: list(rw) for ctx, rw in g.best.items()}}}


def from_data(data):
    """A Model as `to_data` saw it, without rebuilding it from the extract."""
    g = Guesser.__new__(Guesser)
    g.min_support, g.max_ctx = int(data['guesser']['min_support']), int(data['guesser']['max_ctx'])
    g.best = {str(ctx): (str(strip), str(add)) for ctx, (strip, add) in data['guesser']['best'].items()}
    m = lexicon.Model.__new__(lexicon.Model)
    m.lex = {str(f): str(l) for f, l in data['lex'].items()}
    m.count = {str(f): int(n) for f, n in data['count'].items()}
    m.guesser = g
    return m


def read_cache(cache):
    """The cached models, or None when the file is not a cache this code wrote."""
    try:
        with gzip.open(cache, 'rt', encoding='utf-8') as fh:
            data = json.load(fh)
        if data.get('version') != CACHE_VERSION:
            return None
        return tuple(from_data(m) for m in data['models'])
    except (OSError, ValueError, KeyError, TypeError, AttributeError):
        return None


def load():
    extract = os.environ.get('HR_LEXICON_EXTRACT')
    if not extract:
        raise SystemExit('set HR_LEXICON_EXTRACT to the path of agg_s10.tsv.gz (see ../README.md)')
    cache = os.path.join(HERE, 'out', 'models.json.gz')
    deps = [os.path.join(HERE, '..', f) for f in ('overrides.tsv', 'lexicon.py', 'guesser.py')]
    deps.append(os.path.abspath(__file__))
    if os.path.exists(cache) and all(os.path.getmtime(cache) > os.path.getmtime(d) for d in deps):
        models = read_cache(cache)
        if models is not None:
            return models
    print('building models (a minute or two)...', file=sys.stderr, flush=True)
    models = lexicon.build(extract, deps[0])
    os.makedirs(os.path.dirname(cache), exist_ok=True)
    tmp = cache + '.tmp'
    with gzip.open(tmp, 'wt', encoding='utf-8', compresslevel=1) as fh:
        json.dump({'version': CACHE_VERSION, 'models': [to_data(m) for m in models]}, fh,
                  ensure_ascii=False, separators=(',', ':'))
    os.replace(tmp, cache)
    return models
