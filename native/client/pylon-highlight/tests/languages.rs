mod common;

use common::check;
use pylon_highlight::Class::*;
use pylon_highlight::{Language, language_for_extension, language_for_tag};

const TAGS: [(Language, &[&str]); 16] = [
    (
        Language::JavaScript,
        &["javascript", "js", "jsx", "mjs", "cjs"],
    ),
    (
        Language::TypeScript,
        &["typescript", "ts", "tsx", "mts", "cts"],
    ),
    (Language::Python, &["python", "py", "gyp", "ipython"]),
    (Language::Json, &["json", "jsonc"]),
    (Language::Bash, &["bash", "sh", "zsh"]),
    (Language::Css, &["css"]),
    (
        Language::Xml,
        &[
            "xml", "html", "xhtml", "rss", "atom", "xjb", "xsd", "xsl", "plist", "wsf", "svg",
        ],
    ),
    (Language::Rust, &["rust", "rs"]),
    (Language::Go, &["go", "golang"]),
    (Language::Java, &["java", "jsp"]),
    (Language::C, &["c", "h"]),
    (
        Language::Cpp,
        &["cpp", "cc", "c++", "h++", "hpp", "hh", "hxx", "cxx"],
    ),
    (Language::CSharp, &["csharp", "cs", "c#"]),
    (Language::Sql, &["sql"]),
    (Language::Markdown, &["markdown", "md", "mkdown", "mkd"]),
    (Language::Yaml, &["yaml", "yml"]),
];

#[test]
fn every_tag_and_alias_names_its_language_in_any_case() {
    for (language, names) in TAGS {
        for name in names {
            assert_eq!(language_for_tag(name), Some(language), "{name}");
            assert_eq!(language_for_tag(&name.to_uppercase()), Some(language));
            assert_eq!(language_for_extension(name), Some(language), "{name}");
            assert_eq!(language_for_extension(&name.to_uppercase()), Some(language));
        }
    }
    let listed: Vec<Language> = TAGS.iter().map(|(l, _)| *l).collect();
    assert_eq!(listed, Language::ALL);
}

#[test]
fn unknown_and_missing_tags_have_no_language() {
    for name in [
        "", "toml", "txt", "text", "mermaid", "diff", "nix", "kotlin", "php", "scss", "ini",
        "mdown", " js", "js ", "shell",
    ] {
        assert_eq!(language_for_tag(name), None, "{name:?}");
    }
}

#[test]
fn mdown_is_markdown_as_an_extension_only() {
    assert_eq!(language_for_extension("mdown"), Some(Language::Markdown));
    assert_eq!(language_for_extension("MDown"), Some(Language::Markdown));
    assert_eq!(language_for_tag("mdown"), None);
    assert_eq!(language_for_extension("toml"), None);
    assert_eq!(language_for_extension(""), None);
}

#[test]
fn javascript_statements() {
    check(
        Language::JavaScript,
        "import x from 'mod';\nexport default class Foo extends Bar {}",
        &[
            ("import", Keyword),
            ("from", Keyword),
            ("'mod'", String),
            ("export", Keyword),
            ("default", Keyword),
            ("class", Keyword),
            ("Foo", Title),
            ("extends", Keyword),
            ("Bar", Title),
        ],
    );
    check(
        Language::JavaScript,
        "const n = new Map(); await go(0x1fn, 1_000.5e-3, .5, null, this.a?.if)",
        &[
            ("const", Keyword),
            ("new", Keyword),
            ("Map", Builtin),
            ("await", Keyword),
            ("go", Title),
            ("0x1fn", Number),
            ("1_000.5e-3", Number),
            (".5", Number),
            ("null", Literal),
            ("this", Keyword),
        ],
    );
}

#[test]
fn javascript_template_strings_return_to_the_string_after_each_substitution() {
    check(
        Language::JavaScript,
        r"`a ${x + 1} b ${ {k: `in ${2}`} } \` ${y}`;z",
        &[
            ("`a ", String),
            ("1", Number),
            (" b ", String),
            ("k", Attribute),
            ("`in ", String),
            ("2", Number),
            ("`", String),
            (r" \` ", String),
            ("`", String),
        ],
    );
}

#[test]
fn javascript_tells_regular_expressions_from_division() {
    check(
        Language::JavaScript,
        r#"x = /a\/b[/]"+/gi; y = a / b / c; z = (1) / 2; return /'/.test(s)"#,
        &[
            (r#"/a\/b[/]"+/gi"#, Regexp),
            ("1", Number),
            ("2", Number),
            ("return", Keyword),
            ("/'/", Regexp),
            ("test", Title),
        ],
    );
    // One that does not close on its line is not one.
    check(Language::JavaScript, "a = /x\n'/'", &[("'/'", String)]);
}

#[test]
fn javascript_comments_keys_and_elements() {
    check(
        Language::JavaScript,
        "#!/usr/bin/env node\n// 'a\n/* \"b */ o = { key: 1, type: 'x' }",
        &[
            ("#!/usr/bin/env node", Meta),
            ("// 'a", Comment),
            ("/* \"b */", Comment),
            ("key", Attribute),
            ("1", Number),
            ("type", Attribute),
            ("'x'", String),
        ],
    );
    check(
        Language::JavaScript,
        "return <p id=\"a\">Don't {n}</p>",
        &[
            ("return", Keyword),
            ("p", Name),
            ("\"a\"", String),
            ("p", Name),
        ],
    );
}

#[test]
fn typescript_types_and_decorators() {
    check(
        Language::TypeScript,
        "@Component({sel: 'x'}) export class A<T> implements I { private p: string; }",
        &[
            ("@Component", Meta),
            ("sel", Attribute),
            ("'x'", String),
            ("export", Keyword),
            ("class", Keyword),
            ("A", Title),
            ("implements", Keyword),
            ("I", Title),
            ("private", Keyword),
            ("string", Builtin),
        ],
    );
    check(
        Language::TypeScript,
        "interface F { readonly a?: number }\ntype X = keyof typeof y | never; x! / 2 / 3",
        &[
            ("interface", Keyword),
            ("F", Title),
            ("readonly", Keyword),
            ("number", Builtin),
            ("type", Keyword),
            ("keyof", Keyword),
            ("typeof", Keyword),
            ("never", Builtin),
            ("2", Number),
            ("3", Number),
        ],
    );
    check(
        Language::TypeScript,
        "declare namespace N { enum E {} }",
        &[
            ("declare", Keyword),
            ("namespace", Keyword),
            ("N", Title),
            ("enum", Keyword),
            ("E", Title),
        ],
    );
    // Type words mean nothing in JavaScript.
    check(Language::JavaScript, "interface + string", &[]);
}

#[test]
fn python_definitions_and_numbers() {
    check(
        Language::Python,
        "#!/usr/bin/python\n@dec.x(1)\nclass Foo(Base):\n    def m(self, a: int = 0x1F) -> None: # c\n        return len(a) + 1.5e-3j",
        &[
            ("#!/usr/bin/python", Comment),
            ("@dec.x", Meta),
            ("1", Number),
            ("class", Keyword),
            ("Foo", Title),
            ("def", Keyword),
            ("m", Title),
            ("self", Keyword),
            ("int", Builtin),
            ("0x1F", Number),
            ("None", Literal),
            ("# c", Comment),
            ("return", Keyword),
            ("len", Builtin),
            ("1.5e-3j", Number),
        ],
    );
}

#[test]
fn python_triple_quotes_and_prefixes() {
    check(
        Language::Python,
        "\"\"\"Doc\n \"q\" # not a comment\n\"\"\" x '''a''' rb'\\x00' u\"n\\\"o\" ''",
        &[
            ("\"\"\"Doc\n \"q\" # not a comment\n\"\"\"", String),
            ("'''a'''", String),
            ("rb'\\x00'", String),
            ("u\"n\\\"o\"", String),
            ("''", String),
        ],
    );
}

#[test]
fn python_f_strings_highlight_their_fields() {
    check(
        Language::Python,
        "f\"v={a!r:>10} {d['x']} {{}}\" + F'{ {1: None}[1] }.'",
        &[
            ("f\"v=", String),
            ("10", Number),
            (" ", String),
            ("'x'", String),
            (" {{}}\"", String),
            ("F'", String),
            ("1", Number),
            ("None", Literal),
            ("1", Number),
            (".'", String),
        ],
    );
}

#[test]
fn python_match_is_a_keyword_only_as_a_statement() {
    check(
        Language::Python,
        "match x:\n    case _: pass\nmatch = re.match(case)",
        &[("match", Keyword), ("case", Keyword), ("pass", Keyword)],
    );
    check(
        Language::Python,
        "match = {1: 2}\ncase(x)[1:]\n",
        &[("1", Number), ("2", Number), ("1", Number)],
    );
}

#[test]
fn json_keys_values_and_comments() {
    check(
        Language::Json,
        "// c\n{ \"a\" : \"s\\\"\\n\", \"b\": [-1.5e+3, true, null], /* d */ \"e\"\n: {} }",
        &[
            ("// c", Comment),
            ("\"a\"", Attribute),
            ("\"s\\\"\\n\"", String),
            ("\"b\"", Attribute),
            ("-1.5e+3", Number),
            ("true", Literal),
            ("null", Literal),
            ("/* d */", Comment),
            ("\"e\"", Attribute),
        ],
    );
}

#[test]
fn bash_variables_strings_and_command_substitution() {
    check(
        Language::Bash,
        "export P=\"$HOME/bin:${PATH:-x}\" N=1 # c",
        &[
            ("export", Builtin),
            ("\"", String),
            ("$HOME", Variable),
            ("/bin:", String),
            ("${PATH:-x}", Variable),
            ("\"", String),
            ("# c", Comment),
        ],
    );
    check(
        Language::Bash,
        "echo \"a $(cat \"b c\" | sort) d\" 'e $f' $((N+1)) \"$((2*(3)))!\" $# a#b",
        &[
            ("echo", Builtin),
            ("\"a ", String),
            ("cat", Builtin),
            ("\"b c\"", String),
            ("sort", Builtin),
            (" d\"", String),
            ("'e $f'", String),
            ("\"", String),
            ("!\"", String),
            ("$#", Variable),
        ],
    );
}

#[test]
fn bash_keywords_and_builtins_only_where_a_command_goes() {
    check(
        Language::Bash,
        "for f in a b; do echo done test $f; done\nif true; then ./run test; fi",
        &[
            ("for", Keyword),
            ("in", Keyword),
            ("do", Keyword),
            ("echo", Builtin),
            ("$f", Variable),
            ("done", Keyword),
            ("if", Keyword),
            ("true", Literal),
            ("then", Keyword),
            ("fi", Keyword),
        ],
    );
    check(
        Language::Bash,
        "#!/bin/sh\nfunction a { sudo ls; }\nb () { case $1 in x) exit 0;; esac }",
        &[
            ("#!/bin/sh", Meta),
            ("function", Keyword),
            ("a", Title),
            ("sudo", Builtin),
            ("ls", Builtin),
            ("b", Title),
            ("case", Keyword),
            ("$1", Variable),
            ("in", Keyword),
            ("exit", Builtin),
            ("esac", Keyword),
        ],
    );
}

#[test]
fn bash_heredocs_are_strings_to_their_delimiter() {
    check(
        Language::Bash,
        "cat <<-EOF > out\n\thello $USER 'x\n\tEOF\necho",
        &[
            ("cat", Builtin),
            ("EOF", String),
            ("\thello $USER 'x\n\tEOF", String),
            ("echo", Builtin),
        ],
    );
    check(
        Language::Bash,
        "cat <<'A' <<B\n1\nA\n2\nB\nls",
        &[
            ("cat", Builtin),
            ("'A'", String),
            ("B", String),
            ("1\nA", String),
            ("2\nB", String),
            ("ls", Builtin),
        ],
    );
    check(
        Language::Bash,
        "cat <<E\r\nx\r\nE\r\nls",
        &[
            ("cat", Builtin),
            ("E", String),
            ("x\r\nE\r", String),
            ("ls", Builtin),
        ],
    );
}

#[test]
fn bash_shifts_and_here_strings_open_no_heredoc() {
    check(
        Language::Bash,
        "echo $((a << b)) <<< word\nls",
        &[("echo", Builtin), ("ls", Builtin)],
    );
}

#[test]
fn css_selectors_and_declarations() {
    check(
        Language::Css,
        "a:hover::after, .c > #i[href^=\"x\"] { color: #fff !important; margin: -1.5em 0 10% }",
        &[
            ("a", SelectorTag),
            (":hover", SelectorPseudo),
            ("::after", SelectorPseudo),
            (".c", SelectorClass),
            ("#i", SelectorId),
            ("[href^=", SelectorAttr),
            ("\"x\"", String),
            ("]", SelectorAttr),
            ("color", Attribute),
            ("#fff", Number),
            ("!important", Meta),
            ("margin", Attribute),
            ("-1.5em", Number),
            ("0", Number),
            ("10%", Number),
        ],
    );
}

#[test]
fn css_at_rules_functions_and_nesting() {
    check(
        Language::Css,
        "/* c */ @media screen and (max-width: 600px) { .a { &:focus { --v: url(a.png) } } }",
        &[
            ("/* c */", Comment),
            ("@media", Keyword),
            ("and", Keyword),
            ("max-width", Attribute),
            ("600px", Number),
            (".a", SelectorClass),
            (":focus", SelectorPseudo),
            ("--v", Attribute),
            ("url", Builtin),
            ("a.png", String),
        ],
    );
    check(
        Language::Css,
        "@keyframes k { from { opacity: 0 } 50% { width: calc(100% - var(--w)) } }",
        &[
            ("@keyframes", Keyword),
            ("from", SelectorTag),
            ("opacity", Attribute),
            ("0", Number),
            ("50%", Number),
            ("width", Attribute),
            ("calc", Builtin),
            ("100%", Number),
            ("var", Builtin),
        ],
    );
}

#[test]
fn css_declarations_outside_a_block() {
    check(
        Language::Css,
        "color: red;\nfont: 12px \"a;}\"",
        &[
            ("color", Attribute),
            ("font", Attribute),
            ("12px", Number),
            ("\"a;}\"", String),
        ],
    );
}

#[test]
fn html_tags_attributes_comments_and_entities() {
    check(
        Language::Xml,
        "<?xml version=\"1.0\"?><!DOCTYPE html><!-- <a> -->\n<a x='1' y=z w>it's &amp; &#x27; & b < c<br/></a>",
        &[
            ("<?xml version=", Meta),
            ("\"1.0\"", String),
            ("?>", Meta),
            ("<!DOCTYPE html>", Meta),
            ("<!-- <a> -->", Comment),
            ("a", Name),
            ("x", Attribute),
            ("'1'", String),
            ("y", Attribute),
            ("z", String),
            ("w", Attribute),
            ("&amp;", Symbol),
            ("&#x27;", Symbol),
            ("br", Name),
            ("a", Name),
        ],
    );
}

#[test]
fn html_script_and_style_contents_are_highlighted() {
    check(
        Language::Xml,
        "<style>b { color: red }</style><SCRIPT type=\"module\">let a = \"</b>\"; // x</Script>ok",
        &[
            ("style", Name),
            ("b", SelectorTag),
            ("color", Attribute),
            ("style", Name),
            ("SCRIPT", Name),
            ("type", Attribute),
            ("\"module\"", String),
            ("let", Keyword),
            ("\"</b>\"", String),
            ("// x", Comment),
            ("Script", Name),
        ],
    );
}

#[test]
fn rust_lifetimes_and_character_literals() {
    check(
        Language::Rust,
        r"fn f<'a>(x: &'a str) { ('x', '\'', '\u{1F600}', 'é', b'\n'); 'outer: loop { break 'outer; } }",
        &[
            ("fn", Keyword),
            ("f", Title),
            ("'a", Symbol),
            ("'a", Symbol),
            ("str", Type),
            ("'x'", String),
            (r"'\''", String),
            (r"'\u{1F600}'", String),
            ("'é'", String),
            (r"b'\n'", String),
            ("'outer", Symbol),
            ("loop", Keyword),
            ("break", Keyword),
            ("'outer", Symbol),
        ],
    );
}

#[test]
fn rust_raw_strings_and_raw_identifiers() {
    check(
        Language::Rust,
        "r#\"a \"q\" \"# r\"\\\" br##\"x\"# y\"## b\"\\\"\" c\"z\" r#type",
        &[
            ("r#\"a \"q\" \"#", String),
            ("r\"\\\"", String),
            ("br##\"x\"# y\"##", String),
            ("b\"\\\"\"", String),
            ("c\"z\"", String),
        ],
    );
}

#[test]
fn rust_nested_comments_attributes_and_macros() {
    check(
        Language::Rust,
        "//! d\n/* a /* b */ c */ #[cfg(feature = \"x]\")] println!(\"{}\", 1_000u32 != 0xFF);",
        &[
            ("//! d", Comment),
            ("/* a /* b */ c */", Comment),
            ("#[cfg(feature = ", Meta),
            ("\"x]\"", String),
            (")]", Meta),
            ("println!", Builtin),
            ("\"{}\"", String),
            ("1_000u32", Number),
            ("0xFF", Number),
        ],
    );
}

#[test]
fn rust_names_and_types() {
    check(
        Language::Rust,
        "pub struct Foo { v: Vec<u8> } impl Foo { async fn new(mut self) -> Result<Self, E> { let mut n: f64 = 2.5f64; Some(a.b()).await } }",
        &[
            ("pub", Keyword),
            ("struct", Keyword),
            ("Foo", Title),
            ("Vec", Type),
            ("u8", Type),
            ("impl", Keyword),
            ("async", Keyword),
            ("fn", Keyword),
            ("new", Title),
            ("mut", Keyword),
            ("self", Keyword),
            ("Result", Type),
            ("Self", Keyword),
            ("let", Keyword),
            ("mut", Keyword),
            ("n", Variable),
            ("f64", Type),
            ("2.5f64", Number),
            ("Some", Literal),
            ("b", Title),
            ("await", Keyword),
        ],
    );
}

#[test]
fn go_functions_strings_and_types() {
    check(
        Language::Go,
        "// c\nfunc (s *S) M(x ...any) (int, error) { r := '\\n'; q := `a\\` + \"b\"; return len(q), nil }",
        &[
            ("// c", Comment),
            ("func", Keyword),
            ("M", Title),
            ("any", Type),
            ("int", Type),
            ("error", Type),
            ("'\\n'", String),
            ("`a\\`", String),
            ("\"b\"", String),
            ("return", Keyword),
            ("len", Builtin),
            ("nil", Literal),
        ],
    );
    check(
        Language::Go,
        "func main() {}; var f = func(a int) error { return nil } /* 0x1p-2 */ 1.5i 0o17 x.type",
        &[
            ("func", Keyword),
            ("main", Title),
            ("var", Keyword),
            ("func", Keyword),
            ("int", Type),
            ("error", Type),
            ("return", Keyword),
            ("nil", Literal),
            ("/* 0x1p-2 */", Comment),
            ("1.5i", Number),
            ("0o17", Number),
        ],
    );
}

#[test]
fn java_declarations_annotations_and_text_blocks() {
    check(
        Language::Java,
        "@Override public final class Foo<T> extends Bar { char c = '\\''; String s = \"\"\"\n  t \"q\" \"\"\"; }",
        &[
            ("@Override", Meta),
            ("public", Keyword),
            ("final", Keyword),
            ("class", Keyword),
            ("Foo", Title),
            ("extends", Keyword),
            ("Bar", Title),
            ("char", Type),
            ("'\\''", String),
            ("\"\"\"\n  t \"q\" \"\"\"", String),
        ],
    );
    check(
        Language::Java,
        "/** d */ List<String> get(int[] a) { if (a == null) return this.size(100_000L); } // e",
        &[
            ("/** d */", Comment),
            ("get", Title),
            ("int", Type),
            ("if", Keyword),
            ("null", Literal),
            ("return", Keyword),
            ("this", Builtin),
            ("100_000L", Number),
            ("// e", Comment),
        ],
    );
}

#[test]
fn c_preprocessor_lines() {
    check(
        Language::C,
        "#include <stdio.h>\n  #define M(a) (a) \\\n  + 1 // c\n#error don't\nx",
        &[
            ("#", Meta),
            ("include", Keyword),
            (" ", Meta),
            ("<stdio.h>", String),
            ("#", Meta),
            ("define", Keyword),
            (" M(a) (a) \\\n  + 1 ", Meta),
            ("// c", Comment),
            ("#", Meta),
            ("error", Keyword),
            (" don", Meta),
            ("'t", String),
        ],
    );
}

#[test]
fn c_types_literals_and_functions() {
    check(
        Language::C,
        "static const char *s = \"a\\\"b\" L\"w\" u8\"z\"; int main(void) { size_t n = 0xFFULL; return NULL == f('\\x41'); } /* e */",
        &[
            ("static", Type),
            ("const", Type),
            ("char", Type),
            ("\"a\\\"b\"", String),
            ("L\"w\"", String),
            ("u8\"z\"", String),
            ("int", Type),
            ("main", Title),
            ("void", Type),
            ("size_t", Type),
            ("0xFFULL", Number),
            ("return", Keyword),
            ("NULL", Literal),
            ("'\\x41'", String),
            ("/* e */", Comment),
        ],
    );
    // C++ words are names in C.
    check(Language::C, "new class = this;", &[]);
}

#[test]
fn cpp_raw_strings_separators_and_classes() {
    check(
        Language::Cpp,
        "template <typename T> class Foo : public Bar { auto s = R\"x(raw )\" still)x\"; int n = 1'000'000; nullptr; std::cout << this->y; };",
        &[
            ("template", Keyword),
            ("typename", Keyword),
            ("class", Keyword),
            ("Foo", Title),
            ("public", Keyword),
            ("auto", Keyword),
            ("R\"x(raw )\" still)x\"", String),
            ("int", Type),
            ("1'000'000", Number),
            ("nullptr", Literal),
            ("std", Builtin),
            ("cout", Builtin),
            ("this", Keyword),
        ],
    );
}

#[test]
fn csharp_verbatim_interpolated_and_raw_strings() {
    check(
        Language::CSharp,
        "@\"c:\\ \"\"q\"\"\" $\"hi {name,5:N2} {{x}}\" \"\"\"r \"x\" \"\"\" $@\"\\{a[\"k\"]}\\\" 'c' @if",
        &[
            ("@\"c:\\ \"\"q\"\"\"", String),
            ("$\"hi ", String),
            ("5", Number),
            (" {{x}}\"", String),
            ("\"\"\"r \"x\" \"\"\"", String),
            ("$@\"\\", String),
            ("\"k\"", String),
            ("\\\"", String),
            ("'c'", String),
            ("if", Keyword),
        ],
    );
}

#[test]
fn csharp_regions_types_and_methods() {
    check(
        Language::CSharp,
        "#region X\n/// <summary>d</summary>\npublic sealed class Foo { async Task<int> M(string a) => await T.F(a ?? null, 1.5m); }",
        &[
            ("#", Meta),
            ("region", Keyword),
            (" X", Meta),
            ("/// <summary>d</summary>", Comment),
            ("public", Keyword),
            ("sealed", Keyword),
            ("class", Keyword),
            ("Foo", Title),
            ("async", Keyword),
            ("int", Builtin),
            ("M", Title),
            ("string", Builtin),
            ("await", Keyword),
            ("null", Literal),
            ("1.5m", Number),
        ],
    );
}

#[test]
fn sql_words_in_any_case_strings_and_comments() {
    check(
        Language::Sql,
        "-- c\nSELECT count(*) AS n, 'it''s' FROM \"select\" `from` /* b */ Where a<>1.5 And b Is Null;",
        &[
            ("-- c", Comment),
            ("SELECT", Keyword),
            ("count", Builtin),
            ("*", Operator),
            ("AS", Keyword),
            ("'it''s'", String),
            ("FROM", Keyword),
            ("/* b */", Comment),
            ("Where", Keyword),
            ("<>", Operator),
            ("1.5", Number),
            ("And", Keyword),
            ("Is", Keyword),
            ("Null", Keyword),
        ],
    );
    check(
        Language::Sql,
        "create table t (id integer primary key, v VARCHAR(20) default true, count int)",
        &[
            ("create", Keyword),
            ("table", Keyword),
            ("integer", Type),
            ("primary", Keyword),
            ("key", Keyword),
            ("VARCHAR", Type),
            ("20", Number),
            ("default", Keyword),
            ("true", Literal),
            ("int", Type),
        ],
    );
}

#[test]
fn markdown_blocks() {
    check(
        Language::Markdown,
        "# Title *x*\nSetext\n======\n> quote **b**\n- item\n10. ten\n* * *\n",
        &[
            ("# Title *x*", Section),
            ("Setext", Section),
            ("======", Section),
            ("> quote **b**", Quote),
            ("-", Bullet),
            ("10.", Bullet),
        ],
    );
    check(
        Language::Markdown,
        "```js\nvar a = '*'\n```\ntext\n\n    indented *x*\n\n~~~~\n~~~\n",
        &[
            ("```js\nvar a = '*'\n```", Code),
            ("    indented *x*", Code),
            ("~~~~\n~~~\n", Code),
        ],
    );
}

#[test]
fn markdown_inline_marks() {
    check(
        Language::Markdown,
        "**bold** __b__ *it* _it_ `co*de` ``a`b`` [text](http://x_y) ![img](u) <b>h</b> snake_case_name 2 * 3 * 4",
        &[
            ("**bold**", Strong),
            ("__b__", Strong),
            ("*it*", Emphasis),
            ("_it_", Emphasis),
            ("`co*de`", Code),
            ("``a`b``", Code),
            ("text", String),
            ("img", String),
            ("b", Name),
            ("b", Name),
        ],
    );
    check(
        Language::Markdown,
        "[ref]: http://x\n[a][ref] <http://y> \\*no\\* `open [no] (x)",
        &[("ref", Symbol), ("a", String), ("ref", Symbol)],
    );
}

#[test]
fn yaml_keys_scalars_and_comments() {
    check(
        Language::Yaml,
        "# c\n---\nname: \"q\\\"\" # t\n'k 2': 'it''s'\nurl: http://x:80/y#z\nn: [1, -2.5e3, true, ~, 2020-01-01T10:00:00Z, 1.2.3]\n",
        &[
            ("# c", Comment),
            ("---", Meta),
            ("name", Attribute),
            ("\"q\\\"\"", String),
            ("# t", Comment),
            ("'k 2'", Attribute),
            ("'it''s'", String),
            ("url", Attribute),
            ("http://x:80/y#z", String),
            ("n", Attribute),
            ("1", Number),
            ("-2.5e3", Number),
            ("true", Literal),
            ("~", Literal),
            ("2020-01-01T10:00:00Z", Number),
            ("1.2.3", String),
        ],
    );
}

#[test]
fn yaml_lists_anchors_tags_and_flow_maps() {
    check(
        Language::Yaml,
        "list:\n  - &a a plain scalar\n  - *a\n  - !!str 10\n  - {x: don't, \"y\":1}\n",
        &[
            ("list", Attribute),
            ("-", Bullet),
            ("&a", Meta),
            ("a plain scalar", String),
            ("-", Bullet),
            ("*a", Meta),
            ("-", Bullet),
            ("!!str", Type),
            ("10", Number),
            ("-", Bullet),
            ("x", Attribute),
            ("don't", String),
            ("\"y\"", Attribute),
            ("1", Number),
        ],
    );
}

#[test]
fn yaml_block_scalars_end_at_the_indentation_of_their_key() {
    check(
        Language::Yaml,
        "- k: |\n    line: not key\n\n    # not comment\n  next: >- # c\n   x\nlast: 1",
        &[
            ("-", Bullet),
            ("k", Attribute),
            ("|", String),
            ("    line: not key\n\n    # not comment", String),
            ("next", Attribute),
            (">-", String),
            ("# c", Comment),
            ("   x", String),
            ("last", Attribute),
            ("1", Number),
        ],
    );
}
