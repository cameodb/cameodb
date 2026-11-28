//! Text analysis: the tokenizers a text field can name, and the one place they are registered.
//!
//! A tokenizer name in a schema is an on-disk contract. The analyzer behind it decides which
//! terms a document writes, and query-time analysis resolves the same name from the same index,
//! so the two agree only while the pipeline behind a name is unchanged. Changing one raises
//! nothing — documents already written simply stop matching the queries that found them — so a
//! change to what a name produces is a breaking change: it ships only with a CHANGELOG entry
//! telling users which fields to reindex. Names say which language, not which algorithm
//! (`hr_stem` is a dictionary lemmatizer, `it_stem` a Snowball stemmer): users pick by language.

mod accents;
mod cjk;
mod code;
mod croatian;
mod german;
mod italian;
mod portuguese;
mod trigram;

use tantivy::Index;
use tantivy::tokenizer::{
    AsciiFoldingFilter, Language, LowerCaser, RawTokenizer, RemoveLongFilter, SimpleTokenizer,
    Stemmer, TextAnalyzer,
};

pub(crate) use accents::SuffixAccents;
pub(crate) use cjk::{CharFold, CjkBigram, KoreanFold};
pub(crate) use code::CodeTokenizer;
pub(crate) use croatian::{CroatianStemmer, SerbianCyrillic};
pub(crate) use german::GermanSpelling;
pub(crate) use italian::ItalianStemmer;
pub(crate) use portuguese::PortuguesePlural;
pub(crate) use trigram::TrigramTokenizer;

/// Longest token, in bytes, that the tokenizing analyzers keep.
///
/// Tantivy's own `default` and `en_stem` cap tokens at 40 bytes, which silently drops the long
/// atoms this engine is routinely asked to match on — hex digests, base64 blobs, opaque keys.
/// A dropped token is invisible: the document indexes, the field reports itself as indexed, and
/// the term simply does not exist to be searched. Both are re-registered under their original
/// names with this cap, and every language analyzer uses it from the start.
///
/// Deliberately a constant rather than a [`StorageConfig`] knob. The cap decides which terms
/// exist on disk, so two shards holding the same data under different caps would answer the
/// same query differently, and nothing in a response would say why.
pub(crate) const MAX_INDEXED_TOKEN_LEN: usize = 128;

/// Every tokenizer a field may name, in the order an error lists them.
///
/// `raw` and `whitespace` are tantivy's builtins, registered by `Index` itself; the rest are
/// registered by [`register_tokenizers`]. A schema naming anything else is refused where it is
/// declared ([`IndexSchema::validate_tokenizers`]): accepted, it would store, take writes into the
/// WAL, and then fail every commit because the writer cannot find the analyzer.
pub const TOKENIZERS: &[&str] = &[
    "default",
    "default_fold",
    "raw",
    "raw_fold",
    "whitespace",
    "trigram",
    "en_stem",
    "cjk",
    "cjk_fold",
    "cjk_ja_fold",
    "cjk_ko_fold",
    "code",
    "code_ident",
    "code_stem",
    "de_stem",
    "de_stem_fold",
    "es_stem",
    "es_stem_fold",
    "fr_stem",
    "fr_stem_fold",
    "hr_stem",
    "hr_stem_fold",
    "it_stem",
    "it_stem_fold",
    "pt_stem",
    "pt_stem_fold",
];

/// The languages tantivy stems on its own, by tokenizer name. Croatian is not among them — see
/// [`CroatianStemmer`] — Portuguese takes a plural step first — see [`PortuguesePlural`] — and
/// Italian has steps around the stemmer — see [`ItalianStemmer`].
const TANTIVY_STEMMED: &[(&str, Language)] = &[
    ("en_stem", Language::English),
    ("de_stem", Language::German),
    ("es_stem", Language::Spanish),
    ("fr_stem", Language::French),
];

/// Whether `name` is a tokenizer this engine can build an index with.
pub(crate) fn is_known_tokenizer(name: &str) -> bool {
    TOKENIZERS.contains(&name)
}

/// Registers this engine's analyzers on an index.
///
/// A `TokenizerManager` is per-[`Index`]-instance and in-memory — nothing about it is persisted
/// with the index — so every instance handed out must pass through here. Both constructors
/// ([`open_tantivy_index`] and [`create_tantivy_index`]) do, and they are the only two in the
/// workspace; an `Index` built any other way silently falls back to the 40-byte builtins, lacks
/// every language analyzer, and writes terms that disagree with the rest of the shard.
pub(crate) fn register_tokenizers(index: &Index) {
    let manager = index.tokenizers();

    // `RemoveLongFilter` keeps tokens strictly shorter than its limit, so the limit is one past
    // the longest token to keep. Off by one here and a digest of exactly the cap disappears.
    //
    // Filter order matches tantivy's own construction of `default` and `en_stem`. Term bytes
    // are whatever the last filter emits, so a reordering here would not raise anything — it
    // would just stop matching the terms already on disk. Stemmers expect lowercase input and
    // do not lowercase themselves.
    let lowercased = || {
        TextAnalyzer::builder(SimpleTokenizer::default())
            .filter(RemoveLongFilter::limit(MAX_INDEXED_TOKEN_LEN + 1))
            .filter(LowerCaser)
    };

    manager.register("default", lowercased().build());
    // `default` with diacritics folded and no language: words in any case, with or without their
    // accents (`zupanija` finds `Županija`), for a field holding names, mixed text or comments in
    // code — what `raw_fold` does for a whole value, done per word. Folding after lowercasing, as
    // every `_fold` analyzer here does.
    manager.register(
        "default_fold",
        lowercased().filter(AsciiFoldingFilter).build(),
    );

    // The whole value as one term, as `raw` keeps it, lowercased and with diacritics folded: a
    // field of names, codes or labels whose case varies in the data (`Vlada Republike Hrvatske`
    // beside `PREDSJEDNICA REPUBLIKE HRVATSKE`) matched exactly, but in any case and with or
    // without diacritics (`rjesenje` finds `RJEŠENJE`). Uncapped, like `raw`: a value is one term
    // whatever its length, and dropping a long one would make it unfindable rather than shorter.
    // A query's value, a prefix, range bounds and an `IN` set all pass through the field's
    // analyzer, so each is folded the same way; hits return the value as written, from redb.
    manager.register(
        "raw_fold",
        TextAnalyzer::builder(RawTokenizer::default())
            .filter(LowerCaser)
            .filter(AsciiFoldingFilter)
            .build(),
    );
    for &(name, language) in TANTIVY_STEMMED {
        manager.register(name, lowercased().filter(Stemmer::new(language)).build());
    }

    // Folded before stemming for the reason `hr_stem_fold` is: `citta` and `città` then take one
    // path to one term. Measured on the Italian gazette, stemming first and folding after lets an
    // accent-free query miss 10% of accented tokens — exactly the `-ità` nouns and `-erà` futures
    // (`sanita`, `attivita`). The price: those stem shorter (`sanità` → `san`) and a future
    // singular no longer meets its other forms. `it_stem` keeps the accent-exact stems.
    manager.register(
        "it_stem_fold",
        lowercased()
            .filter(AsciiFoldingFilter)
            .filter(ItalianStemmer)
            .build(),
    );
    manager.register("it_stem", lowercased().filter(ItalianStemmer).build());

    // Plurals reduced to the singular, and feminines to the masculine, before Snowball, which has
    // no plural step of its own and left `decisões`, `municipais` and `possíveis` apart from their
    // singulars, and `obrigatória` and `portuguesa` from their masculines.
    manager.register(
        "pt_stem",
        lowercased()
            .filter(PortuguesePlural)
            .filter(Stemmer::new(Language::Portuguese))
            .build(),
    );

    // Folded first, as for `it_stem_fold`, then the accent written back on the suffixes the
    // stemmer knows only accented (`negociacion`, `situee`, `situacoes`), and folded again after
    // the stemmer, which can leave a restored accent in the stem. Without the restore, folding
    // first cost 2-3 points of forms reaching their lemma's term; with it, 0.2-2.
    let folded = |language, table| {
        lowercased()
            .filter(AsciiFoldingFilter)
            .filter(SuffixAccents(table))
            .filter(Stemmer::new(language))
            .filter(AsciiFoldingFilter)
    };
    manager.register(
        "es_stem_fold",
        folded(Language::Spanish, accents::SPANISH).build(),
    );
    manager.register(
        "fr_stem_fold",
        folded(Language::French, accents::FRENCH).build(),
    );
    // The plural step reads the restored nasal endings (`decisoes` → `decisões` → `decisão`).
    manager.register(
        "pt_stem_fold",
        lowercased()
            .filter(AsciiFoldingFilter)
            .filter(SuffixAccents(accents::PORTUGUESE))
            .filter(PortuguesePlural)
            .filter(Stemmer::new(Language::Portuguese))
            .filter(AsciiFoldingFilter)
            .build(),
    );

    // German needs no accent restore: its stemmer already drops the umlaut dots. What it misses is
    // the `ae`/`oe`/`ue` spelling, taken to the plain vowel ahead of the fold (for loanwords'
    // accents) and the stemmer.
    manager.register(
        "de_stem_fold",
        lowercased()
            .filter(GermanSpelling)
            .filter(AsciiFoldingFilter)
            .filter(Stemmer::new(Language::German))
            .build(),
    );

    // Serbian Cyrillic is mapped to Latin right after the lower-caser, which it relies on for
    // capitals, and ahead of everything that knows only Latin: the fold, which then takes `ђ`
    // through `đ` to `d` as it takes the Latin letter, and the stemmer. The token cap is applied
    // to the text as written, so a token at the cap whose `џ` becomes `dž` comes out a byte or
    // two over it; the cap is there to keep long atoms, not to bound a term.
    manager.register(
        "hr_stem",
        lowercased()
            .filter(SerbianCyrillic)
            .filter(CroatianStemmer::plain())
            .build(),
    );
    // Folded *before* stemming, into a model built from the corpus folded the same way: text and
    // a query typed without diacritics then take one path to one term. Folding after stemming
    // looked up `fazana` and `fažana` separately and could land them on different words
    // (`fazan`, pheasant, and `fažana`); 8% of the gazette's accented words did.
    manager.register(
        "hr_stem_fold",
        lowercased()
            .filter(SerbianCyrillic)
            .filter(AsciiFoldingFilter)
            .filter(CroatianStemmer::folded())
            .build(),
    );

    // Chinese, Japanese and Korean: each CJK character alone and paired with the next, at one
    // position, so a query word becomes a phrase that matches where its characters stand together.
    // The cap comes last, unlike the chains above: ahead of the split it would drop a whole clause
    // longer than 42 characters, and after it it still drops a Latin atom over the cap.
    let cjk = || TextAnalyzer::builder(SimpleTokenizer::default()).filter(LowerCaser);
    manager.register(
        "cjk",
        cjk()
            .filter(CjkBigram)
            .filter(RemoveLongFilter::limit(MAX_INDEXED_TOKEN_LEN + 1))
            .build(),
    );
    // Traditional Chinese folded to simplified before the pairs are made, so either script finds
    // both. Chinese only: Japanese kanji must not take the fold.
    manager.register(
        "cjk_fold",
        cjk()
            .filter(CharFold::CHINESE)
            .filter(CjkBigram)
            .filter(RemoveLongFilter::limit(MAX_INDEXED_TOKEN_LEN + 1))
            .build(),
    );
    // Japanese old-style kanji folded to the post-war forms, so `淸吉` and `清吉` find each other.
    manager.register(
        "cjk_ja_fold",
        cjk()
            .filter(CharFold::JAPANESE)
            .filter(CjkBigram)
            .filter(RemoveLongFilter::limit(MAX_INDEXED_TOKEN_LEN + 1))
            .build(),
    );
    // Korean Hanja read as Hangul, and jamo composed, so `家族` and `가족` find each other.
    manager.register(
        "cjk_ko_fold",
        cjk()
            .filter(KoreanFold)
            .filter(CjkBigram)
            .filter(RemoveLongFilter::limit(MAX_INDEXED_TOKEN_LEN + 1))
            .build(),
    );

    // Source code: identifiers read in any naming convention. The split needs the case as
    // written, so it is the tokenizer's and the lower-caser comes after it; English stemming
    // last, as in `en_stem`, on the words rather than the whole identifier.
    let code = |tokenizer| {
        TextAnalyzer::builder(tokenizer)
            .filter(RemoveLongFilter::limit(MAX_INDEXED_TOKEN_LEN + 1))
            .filter(LowerCaser)
    };
    manager.register("code", code(CodeTokenizer::parts()).build());
    manager.register("code_ident", code(CodeTokenizer::identifiers()).build());
    manager.register(
        "code_stem",
        code(CodeTokenizer::parts())
            .filter(Stemmer::new(Language::English))
            .build(),
    );

    // Substrings: every window of three characters, lowercased, at consecutive positions, so a
    // substring is a phrase of its trigrams — see [`TrigramTokenizer`]. No length cap: a window is
    // three characters, whatever the text.
    manager.register(
        "trigram",
        TextAnalyzer::builder(TrigramTokenizer::default())
            .filter(LowerCaser)
            .build(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every analyzer named in [`TOKENIZERS`], as tokens, from an index set up the way the store
    /// sets one up.
    fn analyze(tokenizer: &str, text: &str) -> Vec<String> {
        let index = Index::create_in_ram(tantivy::schema::Schema::builder().build());
        register_tokenizers(&index);
        let mut analyzer = index
            .tokenizers()
            .get(tokenizer)
            .unwrap_or_else(|| panic!("{tokenizer} is not registered"));
        let mut stream = analyzer.token_stream(text);
        let mut tokens = Vec::new();
        while stream.advance() {
            tokens.push(stream.token().text.clone());
        }
        tokens
    }

    /// The list validation reads and the registration an index gets are two separate places;
    /// a name in one and not the other passes validation and then fails every commit.
    #[test]
    fn every_listed_tokenizer_is_registered() {
        let index = Index::create_in_ram(tantivy::schema::Schema::builder().build());
        register_tokenizers(&index);
        for name in TOKENIZERS {
            assert!(
                index.tokenizers().get(name).is_some(),
                "{name} is listed as available but no index registers it"
            );
        }
    }

    #[test]
    fn hr_stem_reaches_the_dictionary_form() {
        // Case endings of a noun, an adjective and a verb, including the alternations a suffix
        // stemmer splits: fleeting a (članak/članka), sibilarization (točka/točki), jat (rijeka/rijeci).
        for (text, term) in [
            ("članak članka člankom članci članaka", "članak"),
            ("točka točke točki točaka", "točka"),
            ("Istarska ISTARSKE istarskoj istarskog", "istarski"),
            ("odlučio odlučila odlučili odlučiti", "odlučiti"),
            ("odlučuje odlučuju odlučivati", "odlučivati"),
            ("rijeka rijeke rijeci", "rijeka"),
        ] {
            let terms = analyze("hr_stem", text);
            assert!(terms.iter().all(|t| t == term), "{text}: {terms:?}");
        }
        // Istrian places, including the ones the corpus lemmatized wrongly and overrides fix.
        for (text, term) in [
            ("Umag Umaga Umagu", "umag"),
            ("Vodnjan Vodnjana Vodnjanu", "vodnjan"),
            ("Buje Buja Bujama", "buje"),
            ("Fažana Fažani Fažanu", "fažana"),
        ] {
            let terms = analyze("hr_stem", text);
            assert!(terms.iter().all(|t| t == term), "{text}: {terms:?}");
        }
        // Terms keep their diacritics: this analyzer does not fold. (Common words typed without
        // them often still find their term, because the web corpus has them lemmatized that way:
        // `zupanije` gives `županija` too. `hr_stem_fold` makes that hold for every word.)
        assert_eq!(analyze("hr_stem", "Županije"), vec!["županija".to_string()]);
        assert_eq!(analyze("hr_stem", "zupanije"), vec!["županija".to_string()]);
        // Words the dictionary lacks still lose their endings by the suffix rules.
        assert_eq!(analyze("hr_stem", "qtočkama"), analyze("hr_stem", "qtočka"));
    }

    #[test]
    fn hr_stem_fold_matches_queries_written_without_diacritics() {
        for (plain, accented) in [
            ("zupanije", "županije"),
            ("proracuna", "proračuna"),
            ("opcinsko", "općinsko"),
            ("vijece", "vijeće"),
            ("gradanima", "građanima"),
            // the case the first design got wrong: `fazana` looked up alone found `fazan`
            ("fazana", "Fažana"),
            ("fazani", "Fažani"),
        ] {
            assert_eq!(
                analyze("hr_stem_fold", plain),
                analyze("hr_stem_fold", accented),
                "{plain} must find {accented}"
            );
        }
        // And it still reaches the dictionary form.
        assert_eq!(
            analyze("hr_stem_fold", "Člancima"),
            vec!["clanak".to_string()]
        );
    }

    #[test]
    fn hr_analyzers_read_serbian_cyrillic() {
        for (cyrillic, latin) in [
            ("камен", "kamen"),
            ("Камена каменом", "kamena kamenom"),
            ("ћерка", "ćerka"),
            ("ђак ђаци", "đak đaci"),
            ("љубав", "ljubav"),
            ("њива", "njiva"),
            ("џеп", "džep"),
            ("чаша", "čaša"),
            ("шума", "šuma"),
            ("жена", "žena"),
            ("ЉУБЉАНА Џеп", "Ljubljana Džep"),
            ("Народне песме", "narodne pesme"),
        ] {
            for tokenizer in ["hr_stem", "hr_stem_fold"] {
                assert_eq!(
                    analyze(tokenizer, cyrillic),
                    analyze(tokenizer, latin),
                    "{tokenizer}: {cyrillic} must find {latin}"
                );
            }
        }
        // `hr_stem` keeps the diacritics the mapping writes, so `ћ` and `ч` stay apart as `ć` and
        // `č` do; `hr_stem_fold` joins them as it joins the Latin letters.
        assert_ne!(analyze("hr_stem", "ћерка"), analyze("hr_stem", "черка"));
        assert_eq!(
            analyze("hr_stem_fold", "ћерка"),
            analyze("hr_stem_fold", "черка")
        );
        // A token with a letter outside the Serbian alphabet is left whole, never half-mapped.
        assert_eq!(analyze("hr_stem", "язык"), vec!["язык".to_string()]);
        assert_eq!(
            analyze("hr_stem_fold", "ѓавол"),
            analyze("default", "ѓавол")
        );
    }

    /// The Cyrillic mapping changes nothing for Latin text: every word of the stemmer's sample
    /// analyzes as it did through the chain without it.
    #[test]
    fn hr_analyzers_analyze_latin_as_before() {
        let before = |stemmer: CroatianStemmer, fold: bool| {
            let chain = TextAnalyzer::builder(SimpleTokenizer::default())
                .filter(RemoveLongFilter::limit(MAX_INDEXED_TOKEN_LEN + 1))
                .filter(LowerCaser);
            if fold {
                chain.filter(AsciiFoldingFilter).filter(stemmer).build()
            } else {
                chain.filter(stemmer).build()
            }
        };
        let terms = |analyzer: &mut TextAnalyzer, text: &str| {
            let mut stream = analyzer.token_stream(text);
            let mut tokens = Vec::new();
            while stream.advance() {
                tokens.push(stream.token().text.clone());
            }
            tokens
        };
        let words: Vec<&str> = include_str!("croatian/data/sample.tsv")
            .lines()
            .filter_map(|line| line.split('\t').next())
            .collect();
        assert!(words.len() > 3_000);
        for (name, mut old) in [
            ("hr_stem", before(CroatianStemmer::plain(), false)),
            ("hr_stem_fold", before(CroatianStemmer::folded(), true)),
        ] {
            for word in &words {
                assert_eq!(analyze(name, word), terms(&mut old, word), "{name}: {word}");
            }
        }
    }

    /// Measurement, not a check: Cyrillic text against the same text transliterated by hand.
    ///
    /// `HR_CYRILLIC_SAMPLE` names a JSON-lines file of `{"cyr": ..., "lat": ...}` pairs. Reports,
    /// per analyzer, how many tokens reach a different term than their reference spelling (the
    /// mapping's error, expected zero), and how many the stemmer changed at all.
    #[test]
    #[ignore = "measurement; needs HR_CYRILLIC_SAMPLE"]
    fn measure_hr_cyrillic_against_a_reference() {
        let path = std::env::var("HR_CYRILLIC_SAMPLE").expect("HR_CYRILLIC_SAMPLE");
        let sample = std::fs::read_to_string(&path).expect("read the sample");
        for tokenizer in ["hr_stem", "hr_stem_fold"] {
            let (mut tokens, mut differ, mut stemmed) = (0usize, 0usize, 0usize);
            for line in sample.lines().filter(|line| !line.trim().is_empty()) {
                let pair: serde_json::Value = serde_json::from_str(line).expect("a JSON line");
                let (cyr, lat) = (pair["cyr"].as_str().unwrap(), pair["lat"].as_str().unwrap());
                let (from_cyr, from_lat) = (analyze(tokenizer, cyr), analyze(tokenizer, lat));
                // Under `hr_stem_fold` "changed" counts the fold of a diacritic as well.
                let plain = analyze("default", lat);
                assert_eq!(from_cyr.len(), from_lat.len(), "token count: {cyr}");
                tokens += from_cyr.len();
                differ += from_cyr
                    .iter()
                    .zip(&from_lat)
                    .filter(|(a, b)| a != b)
                    .count();
                stemmed += from_lat.iter().zip(&plain).filter(|(a, b)| a != b).count();
            }
            println!(
                "{tokenizer}: {tokens} tokens, {differ} differ from the reference, \
                 {stemmed} ({:.1}%) changed by the stemmer",
                100.0 * stemmed as f64 / tokens.max(1) as f64
            );
        }
    }

    #[test]
    fn it_stem_fold_matches_queries_written_without_accents() {
        for (plain, accented) in [
            ("citta", "Città"),
            ("attivita", "attività"),
            ("sanita", "SANITÀ"),
            ("perche", "perché"),
            ("procedera", "procederà"),
        ] {
            assert_eq!(
                analyze("it_stem_fold", plain),
                analyze("it_stem_fold", accented),
                "{plain} must find {accented}"
            );
        }
        // Still a stemmer: plurals meet their singular.
        assert_eq!(
            analyze("it_stem_fold", "regolamenti"),
            analyze("it_stem_fold", "regolamento")
        );
        // `it_stem` keeps accents, so there the plain spelling can be another term.
        assert_ne!(analyze("it_stem", "sanita"), analyze("it_stem", "sanità"));
    }

    #[test]
    fn fold_variants_match_queries_written_without_accents() {
        for (tokenizer, plain, accented) in [
            ("es_stem_fold", "informacion", "Información"),
            ("es_stem_fold", "tenian", "tenían"),
            ("es_stem_fold", "espana", "España"),
            ("fr_stem_fold", "situee", "située"),
            ("fr_stem_fold", "premiere", "Première"),
            ("fr_stem_fold", "eleve", "élève"),
            ("pt_stem_fold", "informacao", "informação"),
            ("pt_stem_fold", "decisoes", "decisões"),
            ("pt_stem_fold", "saude", "Saúde"),
            ("de_stem_fold", "haeuser", "Häuser"),
            ("de_stem_fold", "Groesse", "Größe"),
            ("de_stem_fold", "ueber", "über"),
        ] {
            assert_eq!(
                analyze(tokenizer, plain),
                analyze(tokenizer, accented),
                "{tokenizer}: {plain} must find {accented}"
            );
        }
        // Without the fold, the accent-free spelling is another term.
        assert_ne!(analyze("fr_stem", "situee"), analyze("fr_stem", "située"));
        assert_ne!(analyze("de_stem", "haeuser"), analyze("de_stem", "Häuser"));
    }

    /// Folding before stemming hides the suffixes the stemmer knows only accented; the restore
    /// step gives them back, so the fold variants still conflate what the plain stemmers do.
    #[test]
    fn fold_variants_still_conflate_forms() {
        for (tokenizer, a, b) in [
            ("es_stem_fold", "negociación", "negociaciones"),
            ("es_stem_fold", "concejal", "concejales"),
            ("fr_stem_fold", "située", "situé"),
            ("fr_stem_fold", "dernière", "dernier"),
            ("pt_stem_fold", "situação", "situações"),
            ("pt_stem_fold", "questao", "questões"),
            ("pt_stem_fold", "municipal", "municipais"),
            ("de_stem_fold", "Gemeinde", "Gemeinden"),
            ("de_stem_fold", "Haus", "Häuser"),
        ] {
            assert_eq!(
                analyze(tokenizer, a),
                analyze(tokenizer, b),
                "{tokenizer}: {a} / {b}"
            );
        }
    }

    #[test]
    fn tantivy_stemmers_conflate_plurals() {
        for (tokenizer, singular, plural) in [
            // Not `delibera`/`delibere`: Snowball reads `-ere` as an infinitive (`delib`).
            ("it_stem", "regolamento", "regolamenti"),
            ("it_stem", "Consiglio", "consigli"),
            ("it_stem", "anno", "anni"),
            ("it_stem", "italiano", "italiane"),
            ("it_stem_fold", "altro", "altre"),
            ("it_stem_fold", "scrittore", "scrittrici"),
            ("de_stem", "Gemeinde", "Gemeinden"),
            ("fr_stem", "municipal", "municipaux"),
            ("es_stem", "concejal", "concejales"),
            ("pt_stem", "informação", "informações"),
            ("pt_stem", "decisão", "decisões"),
            ("pt_stem", "municipal", "municipais"),
            ("pt_stem", "possível", "possíveis"),
            ("pt_stem", "fácil", "fáceis"),
            ("pt_stem", "lei", "leis"),
            ("pt_stem", "português", "portugueses"),
            ("pt_stem", "Mulher", "mulheres"),
            ("pt_stem", "árvore", "árvores"),
            ("pt_stem", "hectare", "hectares"),
            ("pt_stem", "próximo", "próximos"),
            ("pt_stem", "ano", "anos"),
            ("pt_stem", "obrigatório", "obrigatórias"),
            ("pt_stem", "português", "portuguesas"),
            ("pt_stem", "inúmero", "inúmeras"),
        ] {
            assert_eq!(
                analyze(tokenizer, singular),
                analyze(tokenizer, plural),
                "{tokenizer}: {singular} / {plural}"
            );
        }
    }

    /// `raw_fold` keeps the value whole and meets it in any case, with or without diacritics.
    #[test]
    fn raw_fold_is_one_term_in_any_case() {
        assert_eq!(
            analyze("raw_fold", "PREDSJEDNICA Republike Hrvatske"),
            vec!["predsjednica republike hrvatske".to_string()]
        );
        assert_eq!(
            analyze("raw_fold", "RJEŠENJE"),
            analyze("raw_fold", "rjesenje")
        );
        assert_eq!(
            analyze("raw_fold", "32013R1303"),
            vec!["32013r1303".to_string()]
        );
        // Punctuation is part of the value, as under `raw`.
        assert_eq!(
            analyze("raw_fold", "Austen, Jane"),
            vec!["austen, jane".to_string()]
        );
        // No cap: a value is one term whatever its length.
        let long = "x".repeat(MAX_INDEXED_TOKEN_LEN * 2);
        assert_eq!(analyze("raw_fold", &long), vec![long.clone()]);
    }

    /// `default_fold` is `default` per word, folded: words in any case and with or without their
    /// diacritics, where `default` keeps the diacritics and `raw_fold` keeps the value whole.
    #[test]
    fn default_fold_folds_each_word() {
        assert_eq!(
            analyze("default_fold", "Županija Istarska, ČLANAK 5."),
            ["zupanija", "istarska", "clanak", "5"]
        );
        assert_eq!(
            analyze("default_fold", "Città façade"),
            analyze("default_fold", "citta facade")
        );
        assert_eq!(analyze("default", "Županija"), ["županija"]);
        assert_eq!(
            analyze("raw_fold", "Županija Istarska"),
            ["zupanija istarska"]
        );
    }

    /// Every tokenizing analyzer keeps a token of exactly the cap, not only the two that
    /// existed when the cap was introduced.
    #[test]
    fn language_analyzers_keep_tokens_up_to_the_cap() {
        let digest = "0".repeat(MAX_INDEXED_TOKEN_LEN);
        let over = "0".repeat(MAX_INDEXED_TOKEN_LEN + 1);
        for name in TOKENIZERS
            .iter()
            .filter(|name| !matches!(**name, "raw" | "raw_fold" | "whitespace" | "trigram"))
        {
            assert_eq!(analyze(name, &digest), vec![digest.clone()], "{name}");
            assert!(analyze(name, &over).is_empty(), "{name}");
        }
    }
}
