//! The spell checker: English words of comments and string literals (and, optionally,
//! identifiers split on camelCase and snake_case) checked against an embedded word list
//! (SCOWL size 60, English and American, ~77,000 words compressed to ~200 KB), simple suffix
//! rules, a list of programming terms, the user's dictionary and the solution's. Suggestions
//! are the words of the list at an edit distance of 1 or 2.

use super::syntax::{Language, Token};
use std::collections::HashSet;
use std::io::Read;
use std::ops::Range;
use std::sync::OnceLock;

/// SCOWL (Kevin Atkinson, permissive licence, see README) levels 10–60, English + American.
const WORDS_GZ: &[u8] = include_bytes!("../../assets/dictionary/en.txt.gz");

/// Words of code that are not English but correct in comments and strings.
const PROGRAMMING: &str = "api apis args argv async await auth authn authz backend bool boolean btn buf builtin bytecode cancellable charset checkbox
cli cmd codebase codegen config configs const ctor ctx cwd datetime dbo deserialize deserialized deserializer dev devops dict dir dirs dll dlls dns
docstring dotnet dto dtos enum enums env eof esc eval exe filename filenames filepath fixme foo frontend func funcs getter getters github gitlab
golang goroutine goroutines gzip hashset hostname href html http https iframe impl init inits inline instanceof iter iterable javascript jpeg json jwt
kotlin lambda lambdas len lib libs linq localhost lookup lookups lru maui metadata middleware mutex mutexes namespace namespaces netcore nuget nullable
num oauth async param params parsable passwordless pdb png postgres prepend preprocessor printf proto protobuf ptr readonly realtime refactor
refactored refactoring regex regexes repo repos roslyn runtime runtimes rustc schemas sdk sdks serializer setter setters sqlite src stderr stdin
stdout str struct structs subclass subclasses subdirectory submodule substring sudo svg tcp timestamp timestamps tmp todo toml tooltip tsx tuple
tuples typeof ui uint ulong unary unicode unix untyped uri uris url urls usize utf util utils uuid validator varargs vec webhook webhooks websocket
workflow workflows xaml xml xunit nunit mstest yaml blazor razor csharp npm yarn webpack vite pytest cargo crate crates rustup gofmt gopls clangd
cmake makefile dockerfile kubernetes nginx redis mongodb mysql grpc rpc jsonc csproj sln slnx editorconfig gitignore ide ides intellisense keymap
keymaps lsp linter linters minimap tokenizer tokenize tokenized whitespace bitmask bitwise hashmap hashtable typedef enumerable enumerator
initializer initializers inheritor inheritors overridable deconstruct deconstructor nameof stackalloc sizeof unmanaged winforms wpf asp aspnet
appsettings startup dbcontext viewmodel viewmodels mvvm signalr swagger openapi postman curl wget localhost's";

fn word_list() -> &'static HashSet<String> {
    static WORDS: OnceLock<HashSet<String>> = OnceLock::new();
    WORDS.get_or_init(|| {
        let mut text = String::new();
        let _ = flate2::read::GzDecoder::new(WORDS_GZ).read_to_string(&mut text);
        let mut words: HashSet<String> = text.lines().map(str::to_string).collect();
        words.extend(PROGRAMMING.split_whitespace().map(str::to_string));
        words
    })
}

/// The words of the list by length, for suggestions.
fn by_length() -> &'static Vec<Vec<&'static str>> {
    static BY_LENGTH: OnceLock<Vec<Vec<&'static str>>> = OnceLock::new();
    BY_LENGTH.get_or_init(|| {
        let mut buckets: Vec<Vec<&'static str>> = vec![Vec::new(); 40];
        for word in word_list() {
            if word.len() < buckets.len() {
                buckets[word.len()].push(word.as_str());
            }
        }
        for bucket in &mut buckets {
            bucket.sort_unstable();
        }
        buckets
    })
}

/// Whether a lower-case word is English (the list, a suffix rule, or a user dictionary).
pub fn is_known(word: &str, user: &HashSet<String>) -> bool {
    let words = word_list();
    if words.contains(word) || user.contains(word) {
        return true;
    }
    // Inflections the list may not hold: plurals, tenses, adverbs, agents.
    const SUFFIXES: &[&str] = &["s", "es", "ed", "d", "ing", "ly", "er", "ers", "est", "ness", "ment", "ments", "able", "ability", "ation", "ations", "ize", "izes", "ized", "izing", "ise", "ised", "ising", "ful", "less", "ity"];
    for suffix in SUFFIXES {
        if let Some(stem) = word.strip_suffix(suffix).filter(|s| s.len() >= 3) {
            if words.contains(stem) || user.contains(stem) || words.contains(&format!("{stem}e")) {
                return true;
            }
            // Doubled consonants: "mapped" → "map", "running" → "run".
            let bytes = stem.as_bytes();
            if bytes.len() >= 4 && bytes[bytes.len() - 1] == bytes[bytes.len() - 2] && words.contains(&stem[..stem.len() - 1]) {
                return true;
            }
            // "copies" → "copy".
            if (*suffix == "es" || *suffix == "ed") && stem.ends_with('i') && words.contains(&format!("{}y", &stem[..stem.len() - 1])) {
                return true;
            }
        }
    }
    // Prefixes: "unsorted", "reload", "preload", "nonempty".
    for prefix in ["un", "re", "pre", "non", "sub", "multi", "auto", "over", "under", "de"] {
        if let Some(rest) = word.strip_prefix(prefix).filter(|r| r.len() >= 4) {
            if words.contains(rest) || is_known_simple(rest) {
                return true;
            }
        }
    }
    false
}

fn is_known_simple(word: &str) -> bool {
    let words = word_list();
    ["s", "ed", "ing", "er"].iter().any(|s| word.strip_suffix(s).is_some_and(|stem| words.contains(stem) || words.contains(&format!("{stem}e"))))
}

/// Up to `count` words of the list close to `word` (edit distance 1, then 2), the most similar first.
pub fn suggestions(word: &str, count: usize) -> Vec<String> {
    let word = word.to_lowercase();
    let length = word.chars().count();
    let buckets = by_length();
    let letters = |w: &str| {
        let mut chars: Vec<char> = w.chars().collect();
        chars.sort_unstable();
        chars
    };
    let own = letters(&word);
    let mut found: Vec<(usize, usize, usize, &str)> = Vec::new();
    for len in length.saturating_sub(2).max(2)..=(length + 2).min(buckets.len() - 1) {
        for candidate in &buckets[len] {
            let distance = distance(&word, candidate);
            if distance <= 2 {
                // The same letters swapped first (the most common typo), then the same first letter.
                let anagram = usize::from(letters(candidate) != own);
                let first = usize::from(candidate.chars().next() != word.chars().next());
                found.push((distance, anagram, first, candidate));
            }
        }
    }
    found.sort_by_key(|(distance, anagram, first, candidate)| (*distance, *anagram, *first, candidate.len().abs_diff(length), *candidate));
    found.into_iter().take(count).map(|(_, _, _, c)| c.to_string()).collect()
}

/// Damerau–Levenshtein distance (adjacent transpositions count one), stopping above 2.
fn distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.len().abs_diff(b.len()) > 2 {
        return 3;
    }
    let mut d = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for j in 0..=b.len() {
        d[0][j] = j;
    }
    for i in 1..=a.len() {
        let mut row_min = usize::MAX;
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut value = (d[i - 1][j] + 1).min(d[i][j - 1] + 1).min(d[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                value = value.min(d[i - 2][j - 2] + 1);
            }
            d[i][j] = value;
            row_min = row_min.min(value);
        }
        if row_min > 2 {
            return 3;
        }
    }
    d[a.len()][b.len()]
}

/// The words of a piece of text with their byte range: letters only, split at case changes
/// (`parseJsonFile` → parse, Json, File) and underscores; words in URLs, paths, e-mail
/// addresses and escape sequences are left out.
pub fn words_of(text: &str, offset: usize) -> Vec<(Range<usize>, String)> {
    let mut words = Vec::new();
    // Tokens separated by whitespace: whole tokens that look like URLs or paths are skipped.
    let mut token_start = 0;
    for token in text.split_inclusive(|c: char| c.is_whitespace()) {
        let start = token_start;
        token_start += token.len();
        let trimmed = token.trim_end();
        if trimmed.contains("://") || trimmed.contains('@') || trimmed.contains('\\') || trimmed.matches('/').count() > 1 || trimmed.starts_with('#') || trimmed.contains("{{") {
            continue;
        }
        let chars: Vec<(usize, char)> = trimmed.char_indices().collect();
        let mut i = 0;
        while i < chars.len() {
            if !chars[i].1.is_alphabetic() {
                i += 1;
                continue;
            }
            // A run of letters and digits.
            let run_start = i;
            while i < chars.len() && (chars[i].1.is_alphanumeric()) {
                i += 1;
            }
            let run = &chars[run_start..i];
            // Glued to digits or an apostrophe-s: skip digits; split on case changes.
            if run.iter().any(|(_, c)| c.is_ascii_digit()) {
                continue;
            }
            let mut piece_start = 0;
            for k in 1..=run.len() {
                let boundary = k == run.len() || (run[k].1.is_uppercase() && (run[k - 1].1.is_lowercase() || (k + 1 < run.len() && run[k + 1].1.is_lowercase() && run[k - 1].1.is_uppercase())));
                if boundary {
                    let piece = &run[piece_start..k];
                    let from = start + piece[0].0;
                    let to = start + piece[piece.len() - 1].0 + piece[piece.len() - 1].1.len_utf8();
                    words.push((offset + from..offset + to, text[from..to].to_string()));
                    piece_start = k;
                }
            }
        }
    }
    words
}

/// Whether a word is worth checking: at least 3 letters, not an acronym (all capitals).
fn checkable(word: &str) -> bool {
    word.chars().count() >= 3 && word.chars().any(|c| c.is_lowercase()) && word.is_ascii()
}

/// The misspelled words of a source text: byte range and word. Comments and string literals
/// (strings without a space are keys or identifiers: skipped), and identifiers when asked.
pub fn check(text: &str, language: Language, identifiers: bool, user: &HashSet<String>) -> Vec<(Range<usize>, String)> {
    let mut kinds = vec![Token::Comment, Token::String];
    if identifiers {
        kinds.extend([Token::Function, Token::Type, Token::Property, Token::Parameter, Token::Variable]);
    }
    let ranges: Vec<(Range<usize>, Token)> = match super::todo::token_ranges(language, text, &kinds) {
        // Markdown: the prose, not the code, links' destinations or HTML.
        _ if language == Language::Markdown => super::markdown::prose_ranges(text).into_iter().map(|r| (r, Token::Comment)).collect(),
        Some(ranges) => ranges,
        // Plain text and unknown languages: the whole text is prose.
        None if matches!(language, Language::Plain) => vec![(0..text.len(), Token::Comment)],
        None => return Vec::new(),
    };
    let mut found = Vec::new();
    for (range, token) in ranges {
        let piece = &text[range.clone()];
        if token == Token::String && !piece.trim_matches(|c| c == '"' || c == '\'' || c == '`' || c == '@' || c == '$').contains(' ') {
            continue;
        }
        for (word_range, word) in words_of(piece, range.start) {
            if checkable(&word) && !is_known(&word.to_lowercase(), user) {
                found.push((word_range, word));
            }
        }
    }
    found
}

/// The words of a dictionary file or setting (one per line, `#` comments), lower case.
pub fn parse_dictionary(text: &str) -> HashSet<String> {
    text.lines().map(|l| l.trim().to_lowercase()).filter(|l| !l.is_empty() && !l.starts_with('#')).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn none() -> HashSet<String> {
        HashSet::new()
    }

    #[test]
    fn the_word_list_and_rules_know_english() {
        let user = none();
        for word in ["the", "calculator", "numbers", "walked", "running", "mapped", "copies", "quickly", "reloaded", "unsorted", "async", "json", "refactoring"] {
            assert!(is_known(word, &user), "{word} should be known");
        }
        for word in ["teh", "recieve", "calcualtor", "wrogn"] {
            assert!(!is_known(word, &user), "{word} should not be known");
        }
        let mine: HashSet<String> = parse_dictionary("# mine\nNextIDE\nfrobnicate\n");
        assert!(is_known("frobnicate", &mine) && is_known("frobnicates", &mine) && is_known("nextide", &mine));
        assert!(WORDS_GZ.len() < 1024 * 1024);
    }

    #[test]
    fn suggestions_are_close_words() {
        assert_eq!(suggestions("teh", 3)[0], "the");
        assert!(suggestions("recieve", 3).contains(&"receive".to_string()));
        assert!(suggestions("calcualtor", 3).contains(&"calculator".to_string()));
        assert_eq!(distance("abc", "acb"), 1);
        assert_eq!(distance("kitten", "sitting"), 3);
    }

    #[test]
    fn words_are_split_like_identifiers() {
        let words: Vec<String> = words_of("parseJsonFile HTTPServer snake_case v2 https://exampel.com/a/b don't", 0).into_iter().map(|(_, w)| w).collect();
        assert_eq!(words, ["parse", "Json", "File", "HTTP", "Server", "snake", "case", "don", "t"]);
        let ranged = words_of("a teh", 10);
        assert_eq!(ranged[1], (12..15, "teh".to_string()));
    }

    #[test]
    fn comments_and_sentences_are_checked() {
        let code = "// Calculate teh total\nvar key = \"userNmae\";\nvar text = \"Hello wrold\";\nint totl = 0; // TODO: fix\n";
        let found: Vec<String> = check(code, Language::CSharp, false, &none()).into_iter().map(|(_, w)| w).collect();
        assert_eq!(found, ["teh", "wrold"]);
        let with_identifiers: Vec<String> = check("void CalcualteTotal() { }\n", Language::CSharp, true, &none()).into_iter().map(|(_, w)| w).collect();
        assert_eq!(with_identifiers, ["Calcualte"]);
        assert_eq!(check("Some plain txet here.\n", Language::Plain, false, &none()).len(), 1);
        assert!(check("{\"key\": 1}", Language::Json, false, &none()).is_empty());
    }
}
