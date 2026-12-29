//! What holds for any input: no panic, tokens in order and inside the source,
//! and time proportional to its length.

mod common;
#[path = "common/samples.rs"]
mod samples;

use std::time::{Duration, Instant};

use pylon_highlight::{Class, Language, Token, highlight};
use samples::sample;

#[track_caller]
fn check_shape(language: Language, source: &str, tokens: &[Token]) {
    let mut last = 0;
    for token in tokens {
        let r = &token.range;
        assert!(
            r.start >= last
                && r.start < r.end
                && r.end <= source.len()
                && source.is_char_boundary(r.start)
                && source.is_char_boundary(r.end),
            "{language:?}: bad token {token:?} after {last} in {source:?}"
        );
        last = r.end;
    }
}

fn run(language: Language, source: &str) {
    check_shape(language, source, &highlight(language, source));
}

/// Pieces that each scanner treats specially.
fn pieces(language: Language) -> Vec<&'static str> {
    let shared = [
        " ", " ", "\n", "\r\n", "\t", "a", "x1", "_", "é", "🎉", "\u{a0}", "0", "1.5e+", ".", ",",
        ";", ":", "(", ")", "[", "]", "{", "}", "\"", "'", "\\", "=", "+", "-", "*", "/", "<", ">",
        "!", "?", "#", "$", "@", "%", "&", "|", "^", "~", "`",
    ];
    let own: &[&str] = match language {
        Language::JavaScript | Language::TypeScript => &[
            "//", "/*", "*/", "${", "class ", "return ", "</", "/>", "=>", "...", "?:", "type ",
        ],
        Language::Python => &[
            "\"\"\"", "'''", "f\"", "rb'", "F'''", "{{", "def ", "match ", "case ",
        ],
        Language::Json => &["//", "/*", "*/", "true", "\":", "-1"],
        Language::Bash => &[
            "$(",
            "$((",
            "))",
            "${",
            "<<",
            "<<-",
            "<<<",
            "EOF",
            "<<'E'",
            "E\n",
            "case ",
            "in ",
            "esac",
            "echo ",
            "$'",
            "function ",
            "()",
        ],
        Language::Css => &[
            "/*",
            "*/",
            "@media ",
            "@",
            "url(",
            "--x",
            "#f0",
            "::",
            "50%",
            "!important",
        ],
        Language::Xml => &[
            "<!--",
            "-->",
            "<![CDATA[",
            "]]>",
            "<!",
            "<?",
            "?>",
            "</",
            "/>",
            "<a ",
            "<script>",
            "</script>",
            "<style>",
            "</STYLE",
            "&amp;",
            "&#",
        ],
        Language::Rust => &[
            "//", "/*", "*/", "r#", "r\"", "br##\"", "\"#", "b'", "'a", "#[", "#![", "let ", "fn ",
            "m!", "'\\", "::",
        ],
        Language::Go => &["//", "/*", "*/", "func ", "return "],
        Language::Java => &["//", "/*", "*/", "\"\"\"", "@interface", "class ", "new "],
        Language::C => &[
            "//",
            "/*",
            "*/",
            "#include ",
            "\n#",
            "L\"",
            "u8'",
            "->",
            "_t ",
        ],
        Language::Cpp => &[
            "//",
            "/*",
            "*/",
            "#include ",
            "\n#",
            "R\"",
            "R\"x(",
            ")x\"",
            "1'0",
            "::",
            "class ",
        ],
        Language::CSharp => &[
            "//",
            "/*",
            "*/",
            "\"\"\"",
            "@\"",
            "$\"",
            "$@\"",
            "$$\"\"\"",
            "{{",
            "\"\"",
            "\n#",
            "namespace ",
            "@@",
            "$$",
        ],
        Language::Sql => &["--", "/*", "*/", "''", "select ", "count(", "null"],
        Language::Markdown => &[
            "```", "~~~", "    ", "**", "__", "``", "](", "][", "]:", "</", "<a", "> ", "- ",
            "1. ", "# ", "===", "---",
        ],
        Language::Yaml => &[
            ": ",
            "- ",
            "---",
            "...",
            "|",
            ">-",
            "  ",
            " #",
            "&a",
            "*a",
            "!!",
            "''",
            "true",
            "2020-01-01",
            "%",
        ],
    };
    shared.iter().chain(own).copied().collect()
}

/// xorshift with a fixed seed, so that a failure comes back on the next run.
struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

#[test]
fn random_strings_of_delimiters_give_ordered_tokens_on_character_boundaries() {
    for (index, language) in Language::ALL.into_iter().enumerate() {
        let pieces = pieces(language);
        let mut random = Random(0x9e37_79b9_7f4a_7c15 ^ (index as u64 + 1));
        for _ in 0..2000 {
            let length = random.below(60);
            let source: String = (0..length)
                .map(|_| pieces[random.below(pieces.len())])
                .collect();
            run(language, &source);
        }
    }
}

#[test]
fn every_prefix_and_suffix_of_every_sample_gives_ordered_tokens() {
    for language in Language::ALL {
        let source = sample(language);
        for (at, _) in source.char_indices() {
            run(language, &source[..at]);
            run(language, &source[at..]);
        }
        run(language, source);
    }
}

#[test]
fn every_language_highlights_every_sample() {
    // Also with the sample of another language, which is nonsense to it.
    for language in Language::ALL {
        assert!(!highlight(language, sample(language)).is_empty());
        for other in Language::ALL {
            run(language, sample(other));
        }
    }
}

#[test]
fn unclosed_strings_and_comments_run_to_the_end_of_the_source() {
    use Class::{Code, Comment, Meta, Regexp, String};
    use Language as L;
    let cases: &[(L, &str, Class)] = &[
        (L::JavaScript, "'a\nb", String),
        (L::JavaScript, "\"a\\", String),
        (L::JavaScript, "`a ${1} b\nc", String),
        (L::JavaScript, "/* a\nb", Comment),
        (L::TypeScript, "`a\nb", String),
        (L::TypeScript, "/* a\nb", Comment),
        (L::Python, "'a\nb", String),
        (L::Python, "\"\"\"a\n\"b\"\"", String),
        (L::Python, "f'{x} y\nz", String),
        (L::Json, "\"a\nb", String),
        (L::Json, "/* a\nb", Comment),
        (L::Bash, "echo 'a\nb", String),
        (L::Bash, "echo \"a\nb", String),
        (L::Bash, "echo \"$(x) b\nc", String),
        (L::Bash, "cat <<E\na\nb", String),
        (L::Css, "a { b: 'c\nd", String),
        (L::Css, "/* a\nb", Comment),
        (L::Xml, "<!-- a\nb", Comment),
        (L::Xml, "<a b=\"c\nd", String),
        (L::Xml, "<!DOCTYPE a\nb", Meta),
        (L::Xml, "<script>/* a\nb", Comment),
        (L::Rust, "\"a\nb", String),
        (L::Rust, "r#\"a\"\nb", String),
        (L::Rust, "/* /* a */\nb", Comment),
        (L::Go, "`a\nb", String),
        (L::Go, "\"a\nb", String),
        (L::Go, "/* a\nb", Comment),
        (L::Java, "\"\"\"a\n\"\"", String),
        (L::Java, "/* a\nb", Comment),
        (L::C, "\"a\nb", String),
        (L::C, "/* a\nb", Comment),
        (L::C, "#define a /* b\nc", Comment),
        (L::Cpp, "R\"x(a)\"\nb", String),
        (L::Cpp, "/* a\nb", Comment),
        (L::CSharp, "@\"a\"\"\nb", String),
        (L::CSharp, "\"\"\"a\"\"\nb", String),
        (L::CSharp, "$\"{a} b\nc", String),
        (L::CSharp, "/* a\nb", Comment),
        (L::Sql, "'a''\nb", String),
        (L::Sql, "/* a\nb", Comment),
        (L::Markdown, "```\na\nb", Code),
        (L::Yaml, "a: \"b\nc", String),
        (L::Yaml, "a: 'b''\nc", String),
    ];
    for &(language, source, class) in cases {
        let tokens = highlight(language, source);
        check_shape(language, source, &tokens);
        let last = tokens.last().expect("a token");
        assert_eq!(
            (last.range.end, last.class),
            (source.len(), class),
            "{language:?} {source:?}: {tokens:?}"
        );
    }
    // A regular expression is not a string: left open, it is nothing.
    assert!(
        highlight(L::JavaScript, "x = /a\nb")
            .iter()
            .all(|t| t.class != Regexp)
    );
}

#[test]
fn deep_nesting_does_not_exhaust_the_stack() {
    let openers = [
        "`${", "f'{", "\"$(", "$\"{", "(", "[", "{", "/*", "<a ", "<script>", "- ", "> ", "**[",
        "r#",
    ];
    for language in Language::ALL {
        for opener in openers {
            run(language, &opener.repeat(100_000));
        }
    }
}

fn repeated(piece: &str, characters: usize) -> String {
    let each = piece.chars().count();
    piece.repeat(characters.div_ceil(each))
}

/// The bound is far above what the scan takes and far below what a scan that
/// reads the rest of the source again at each opener would take.
const BOUND: Duration = Duration::from_secs(5);

fn timed(language: Language, source: &str) -> Duration {
    let started = Instant::now();
    let tokens = highlight(language, source);
    let took = started.elapsed();
    check_shape(language, source, &tokens);
    took
}

#[test]
fn two_hundred_thousand_characters_of_each_language() {
    for language in Language::ALL {
        let source = repeated(sample(language), 200_000);
        let took = (0..5).map(|_| timed(language, &source)).min().unwrap();
        println!("sample {language:?}: {:.2} ms", took.as_secs_f64() * 1e3);
        assert!(took < BOUND, "{language:?} took {took:?}");
    }
}

#[test]
fn sources_made_of_openers_that_never_close_stay_linear() {
    let extra = [
        "(/[",
        "=/\\",
        "*a ",
        "_a ",
        "**a ",
        "`a``b```c ",
        "[a](",
        "[a][",
        "[[",
        "'a",
        "<a",
        "<<E ",
        "a(",
        "$(\"",
        "${",
        "r###",
        "R\"(",
        "match x ",
        "url(",
        "@@$",
        "- |\n",
    ];
    for language in Language::ALL {
        let mut worst = (Duration::ZERO, "");
        for piece in pieces(language).into_iter().chain(extra) {
            let took = timed(language, &repeated(piece, 200_000));
            assert!(took < BOUND, "{language:?} took {took:?} on {piece:?}");
            if took > worst.0 {
                worst = (took, piece);
            }
        }
        println!(
            "openers {language:?}: worst {:.2} ms on {:?}",
            worst.0.as_secs_f64() * 1e3,
            worst.1
        );
    }
}
