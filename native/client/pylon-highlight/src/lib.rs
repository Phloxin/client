//! Source code as classed byte ranges, for drawing coloured code blocks and text files.
//!
//! Each language has a hand-written scanner that reads the source once, front to
//! back. It is not a parser: where telling what something is would need one, the
//! text is left plain. There is no language detection; an unknown tag or
//! extension has no [`Language`], and the caller shows the text plain.

use std::ops::Range;

mod bash;
mod c;
mod cpp;
mod csharp;
mod css;
mod go;
mod java;
mod javascript;
mod json;
mod markdown;
mod python;
mod rust;
mod scan;
mod sql;
mod typescript;
mod xml;
mod yaml;

/// A language that can be highlighted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Language {
    JavaScript,
    TypeScript,
    Python,
    Json,
    Bash,
    Css,
    /// XML and HTML, with the script and style elements in their own languages.
    Xml,
    Rust,
    Go,
    Java,
    C,
    Cpp,
    CSharp,
    Sql,
    Markdown,
    Yaml,
}

impl Language {
    /// Every language there is.
    pub const ALL: [Language; 16] = [
        Language::JavaScript,
        Language::TypeScript,
        Language::Python,
        Language::Json,
        Language::Bash,
        Language::Css,
        Language::Xml,
        Language::Rust,
        Language::Go,
        Language::Java,
        Language::C,
        Language::Cpp,
        Language::CSharp,
        Language::Sql,
        Language::Markdown,
        Language::Yaml,
    ];
}

/// What a token is. A theme gives each class its colour or font style; the text
/// between tokens is drawn in the plain text colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Class {
    /// A reserved word, and names such as `this` and `self`.
    Keyword,
    /// The name of a type the language or its standard library provides.
    Type,
    /// A function, value or namespace that is always there.
    Builtin,
    /// `true`, `null`, `None` and the like.
    Literal,
    Number,
    String,
    /// A regular expression literal.
    Regexp,
    Comment,
    /// A preprocessor line, attribute, decorator, annotation, doctype or anchor.
    Meta,
    /// The name of a function or a class.
    Title,
    /// A variable that the syntax marks as one.
    Variable,
    /// A key or property name: JSON and YAML keys, markup attributes, CSS
    /// properties.
    Attribute,
    Operator,
    /// A lifetime or a character entity.
    Symbol,
    /// A markup element's name.
    Name,
    SelectorTag,
    SelectorClass,
    SelectorId,
    SelectorAttr,
    SelectorPseudo,
    /// A Markdown heading.
    Section,
    /// The marker of a list item.
    Bullet,
    /// A Markdown block quote.
    Quote,
    /// Code inside Markdown.
    Code,
    Strong,
    Emphasis,
}

/// A run of the source that has a class.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Token {
    /// UTF-8 byte offsets into the source, on character boundaries.
    pub range: Range<usize>,
    pub class: Class,
}

/// The language a code fence's tag names, in any letter case.
pub fn language_for_tag(tag: &str) -> Option<Language> {
    Some(match tag.to_ascii_lowercase().as_str() {
        "javascript" | "js" | "jsx" | "mjs" | "cjs" => Language::JavaScript,
        "typescript" | "ts" | "tsx" | "mts" | "cts" => Language::TypeScript,
        "python" | "py" | "gyp" | "ipython" => Language::Python,
        "json" | "jsonc" => Language::Json,
        "bash" | "sh" | "zsh" => Language::Bash,
        "css" => Language::Css,
        "xml" | "html" | "xhtml" | "rss" | "atom" | "xjb" | "xsd" | "xsl" | "plist" | "wsf"
        | "svg" => Language::Xml,
        "rust" | "rs" => Language::Rust,
        "go" | "golang" => Language::Go,
        "java" | "jsp" => Language::Java,
        "c" | "h" => Language::C,
        "cpp" | "cc" | "c++" | "h++" | "hpp" | "hh" | "hxx" | "cxx" => Language::Cpp,
        "csharp" | "cs" | "c#" => Language::CSharp,
        "sql" => Language::Sql,
        "markdown" | "md" | "mkdown" | "mkd" => Language::Markdown,
        "yaml" | "yml" => Language::Yaml,
        _ => return None,
    })
}

/// The language of a file with this extension (without the dot), in any letter
/// case. Every fence tag is also an extension.
pub fn language_for_extension(extension: &str) -> Option<Language> {
    if extension.eq_ignore_ascii_case("mdown") {
        return Some(Language::Markdown);
    }
    language_for_tag(extension)
}

/// The tokens of `source`, in order and not overlapping. A string or comment
/// that is never closed runs to the end of the source. Takes time proportional
/// to the length of the source, whatever it holds.
pub fn highlight(language: Language, source: &str) -> Vec<Token> {
    let mut scanner = scan::Scanner::new(source);
    let s = &mut scanner;
    match language {
        Language::JavaScript => javascript::scan(s),
        Language::TypeScript => typescript::scan(s),
        Language::Python => python::scan(s),
        Language::Json => json::scan(s),
        Language::Bash => bash::scan(s),
        Language::Css => css::scan(s),
        Language::Xml => xml::scan(s),
        Language::Rust => rust::scan(s),
        Language::Go => go::scan(s),
        Language::Java => java::scan(s),
        Language::C => c::scan(s),
        Language::Cpp => cpp::scan(s),
        Language::CSharp => csharp::scan(s),
        Language::Sql => sql::scan(s),
        Language::Markdown => markdown::scan(s),
        Language::Yaml => yaml::scan(s),
    }
    scanner.tokens
}
