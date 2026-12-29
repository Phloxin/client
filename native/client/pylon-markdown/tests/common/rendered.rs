// [source, block tree, inline tree], with None where nothing is parsed.
pub const RENDERED: &[(&str, Option<&str>, Option<&str>)] = &[
    (
        "plain text",
        Some(r#"[paragraph["plain text"]]"#),
        Some(r#"["plain text"]"#),
    ),
    (
        "**test**",
        Some(r#"[paragraph[strong["test"]]]"#),
        Some(r#"[strong["test"]]"#),
    ),
    (
        "*em* and _em_",
        Some(r#"[paragraph[em["em"] " and " em["em"]]]"#),
        Some(r#"[em["em"] " and " em["em"]]"#),
    ),
    ("__u__", Some(r#"[paragraph[u["u"]]]"#), Some(r#"[u["u"]]"#)),
    (
        "~~del~~",
        Some(r#"[paragraph[del["del"]]]"#),
        Some(r#"[del["del"]]"#),
    ),
    (
        "`code`",
        Some(r#"[paragraph[inlineCode"code"]]"#),
        Some(r#"[inlineCode"code"]"#),
    ),
    (
        "``a ` b``",
        Some(r#"[paragraph[inlineCode"a ` b"]]"#),
        Some(r#"[inlineCode"a ` b"]"#),
    ),
    (
        "**a *b* c**",
        Some(r#"[paragraph[strong["a " em["b"] " c"]]]"#),
        Some(r#"[strong["a " em["b"] " c"]]"#),
    ),
    (
        "__**x**__",
        Some(r#"[paragraph[u[strong["x"]]]]"#),
        Some(r#"[u[strong["x"]]]"#),
    ),
    (
        "~~**x**~~",
        Some(r#"[paragraph[del[strong["x"]]]]"#),
        Some(r#"[del[strong["x"]]]"#),
    ),
    (
        "***both***",
        Some(r#"[paragraph[em[strong["both"]]]]"#),
        Some(r#"[em[strong["both"]]]"#),
    ),
    (
        "**a",
        Some(r#"[paragraph["*" "*a"]]"#),
        Some(r#"["*" "*a"]"#),
    ),
    ("`a", Some(r#"[paragraph["`a"]]"#), Some(r#"["`a"]"#)),
    (
        "* a *",
        Some(r#"[paragraph["* a " "*"]]"#),
        Some(r#"["* a " "*"]"#),
    ),
    (
        "\\*a\\*",
        Some(r#"[paragraph["*" "a" "*"]]"#),
        Some(r#"["*" "a" "*"]"#),
    ),
    (
        "**\\*\\***",
        Some(r#"[paragraph[strong["*" "*"]]]"#),
        Some(r#"[strong["*" "*"]]"#),
    ),
    (
        "snake_case_word",
        Some(r#"[paragraph["snake" "_case" "_word"]]"#),
        Some(r#"["snake" "_case" "_word"]"#),
    ),
    (
        "[text](https://example.com)",
        Some(r#"[paragraph[link{target="https://example.com" title=undefined}["text"]]]"#),
        Some(r#"[link{target="https://example.com" title=undefined}["text"]]"#),
    ),
    (
        "[**bold** link](https://x.test \"title\")",
        Some(r#"[paragraph[link{target="https://x.test" title="title"}[strong["bold"] " link"]]]"#),
        Some(r#"[link{target="https://x.test" title="title"}[strong["bold"] " link"]]"#),
    ),
    (
        "see https://example.com/path?q=1.",
        Some(
            r#"[paragraph["see " link{target="https://example.com/path?q=1" title=undefined}["https://example.com/path?q=1"] "."]]"#,
        ),
        Some(
            r#"["see " link{target="https://example.com/path?q=1" title=undefined}["https://example.com/path?q=1"] "."]"#,
        ),
    ),
    (
        "<https://example.com>",
        Some(r#"[paragraph[link{target="https://example.com"}["https://example.com"]]]"#),
        Some(r#"[link{target="https://example.com"}["https://example.com"]]"#),
    ),
    (
        "mail <a@b.c>",
        Some(r#"[paragraph["mail " "<a" "@b" ".c" ">"]]"#),
        Some(r#"["mail " "<a" "@b" ".c" ">"]"#),
    ),
    (
        "a  \nb",
        Some(r#"[paragraph["a" br "b"]]"#),
        Some(r#"["a" br "b"]"#),
    ),
    (
        "line1\nline2",
        Some(r#"[paragraph["line1\nline2"]]"#),
        Some(r#"["line1\nline2"]"#),
    ),
    (
        "para1\n\npara2",
        Some(r#"[paragraph["para1"] paragraph["para2"]]"#),
        Some(r#"["para1" "\n\npara2"]"#),
    ),
    (
        "hi <@123>",
        Some(r#"[paragraph["hi " mention{id="123" name="alice"}]]"#),
        Some(r#"["hi " mention{id="123" name="alice"}]"#),
    ),
    (
        "**<@123> and @everyone**",
        Some(r#"[paragraph[strong[mention{id="123" name="alice"} " and " everyone]]]"#),
        Some(r#"[strong[mention{id="123" name="alice"} " and " everyone]]"#),
    ),
    (
        "`<@123> @everyone`",
        Some(r#"[paragraph[inlineCode"<@123> @everyone"]]"#),
        Some(r#"[inlineCode"<@123> @everyone"]"#),
    ),
    (
        "> <@123> said @everyone",
        Some(r#"[blockQuote[paragraph[mention{id="123" name="alice"} " said " everyone]]]"#),
        Some(r#"["> " mention{id="123" name="alice"} " said " everyone]"#),
    ),
    (
        "x@everyone @everyone!",
        Some(r#"[paragraph["x" "@everyone " "@everyone" "!"]]"#),
        Some(r#"["x" "@everyone " "@everyone" "!"]"#),
    ),
    (
        "# h1",
        Some(r#"[heading{level=1}["h1"]]"#),
        Some(r##"["# h1"]"##),
    ),
    (
        "## h2\ntext",
        Some(r#"[heading{level=2}["h2"] paragraph["text"]]"#),
        Some(r##"["#" "# h2\ntext"]"##),
    ),
    (
        "### h3",
        Some(r#"[heading{level=3}["h3"]]"#),
        Some(r##"["#" "#" "# h3"]"##),
    ),
    (
        "#### h4",
        Some(r#"[heading{level=4}["h4"]]"#),
        Some(r##"["#" "#" "#" "# h4"]"##),
    ),
    (
        "text\n#### h4 after text",
        Some(r##"[paragraph["text\n" "#" "#" "#" "# h4 after text"]]"##),
        Some(r##"["text\n" "#" "#" "#" "# h4 after text"]"##),
    ),
    (
        "text\n# heading after text",
        Some(r#"[paragraph["text"] heading{level=1}["heading after text"]]"#),
        Some(r##"["text\n" "# heading after text"]"##),
    ),
    (
        "#nospace",
        Some(r#"[heading{level=1}["nospace"]]"#),
        Some(r##"["#nospace"]"##),
    ),
    (
        "# trailing #",
        Some(r#"[heading{level=1}["trailing"]]"#),
        Some(r##"["# trailing " "#"]"##),
    ),
    (
        "> quote",
        Some(r#"[blockQuote[paragraph["quote"]]]"#),
        Some(r#"["> quote"]"#),
    ),
    (
        "> line one\n> line two",
        Some(r#"[blockQuote[paragraph["line one\nline two"]]]"#),
        Some(r#"["> line one\n" "> line two"]"#),
    ),
    (
        "text\n> quote after text",
        Some(r#"[paragraph["text"] blockQuote[paragraph["quote after text"]]]"#),
        Some(r#"["text\n" "> quote after text"]"#),
    ),
    (
        "> a\n\n> b",
        Some(r#"[blockQuote[paragraph["a"] paragraph["b"]]]"#),
        Some(r#"["> a" "\n\n" "> b"]"#),
    ),
    (
        "> > nested",
        Some(r#"[blockQuote[blockQuote[paragraph["nested"]]]]"#),
        Some(r#"["> " "> nested"]"#),
    ),
    (
        "> **bold\n> across**",
        Some(r#"[blockQuote[paragraph[strong["bold\nacross"]]]]"#),
        Some(r#"["> " strong["bold\n" "> across"]]"#),
    ),
    (
        "```\ncode\n```",
        Some(r#"[codeBlock{lang=undefined onImageClick=fn:openImage}"code"]"#),
        Some(r#"[inlineCode"\ncode\n"]"#),
    ),
    (
        "```js\nconst a = 1\n```",
        Some(r#"[codeBlock{lang="js" onImageClick=fn:openImage}"const a = 1"]"#),
        Some(r#"[inlineCode"js\nconst a = 1\n"]"#),
    ),
    (
        "text\n```\nfence after text\n```",
        Some(
            r#"[paragraph["text"] codeBlock{lang=undefined onImageClick=fn:openImage}"fence after text"]"#,
        ),
        Some(r#"["text\n" inlineCode"\nfence after text\n"]"#),
    ),
    (
        "```\na\n\nb\n```",
        Some(r#"[codeBlock{lang=undefined onImageClick=fn:openImage}"a\n\nb"]"#),
        Some(r#"[inlineCode"\na\n\nb\n"]"#),
    ),
    (
        "```\none\n```\n```\ntwo\n```",
        Some(
            r#"[codeBlock{lang=undefined onImageClick=fn:openImage}"one" codeBlock{lang=undefined onImageClick=fn:openImage}"two"]"#,
        ),
        Some(r#"[inlineCode"\none\n" "\n" inlineCode"\ntwo\n"]"#),
    ),
    (
        "```\nnever closes",
        Some(r#"[paragraph["`" "`" "`\nnever closes"]]"#),
        Some(r#"["`" "`" "`\nnever closes"]"#),
    ),
    (
        "```\n**not bold**\n```",
        Some(r#"[codeBlock{lang=undefined onImageClick=fn:openImage}"**not bold**"]"#),
        Some(r#"[inlineCode"\n**not bold**\n"]"#),
    ),
    (
        "```mermaid\ngraph TD\n```",
        Some(r#"[codeBlock{lang="mermaid" onImageClick=fn:openImage}"graph TD"]"#),
        Some(r#"[inlineCode"mermaid\ngraph TD\n"]"#),
    ),
    (
        "    indented code",
        Some(r#"[codeBlock{lang=undefined}"indented code"]"#),
        Some(r#"["    indented code"]"#),
    ),
    // The next two are tables, with a cell for each column.
    (
        "| a | b |\n| - | - |\n| 1 | **2** |\n\nafter **table**",
        Some(
            r#"[table{align=[null null] cells=[[["1"] [strong["2"]]]] header=[["a"] ["b"]]} paragraph["after " strong["table"]]]"#,
        ),
        Some(
            r#"["| a " "| b " "|\n" "| " "- " "| " "- " "|\n" "| 1 " "| " strong["2"] " " "|" "\n\nafter " strong["table"]]"#,
        ),
    ),
    (
        "a | b\n- | -\n1 | 2\nafter",
        Some(
            r#"[table{align=[null null] cells=[[["1"] ["2"]]] header=[["a"] ["b"]]} paragraph["after"]]"#,
        ),
        Some(r#"["a " "| b\n" "- " "| " "-\n1 " "| 2\nafter"]"#),
    ),
    (
        "a\r\nb\r\n**c**",
        Some(r#"[paragraph["a\nb\n" strong["c"]]]"#),
        Some(r#"["a\nb\n" strong["c"]]"#),
    ),
    (
        "\t**tab**",
        Some(r#"[codeBlock{lang=undefined}"**tab**"]"#),
        Some(r#"["    " strong["tab"]]"#),
    ),
    (
        "**a\tb**",
        Some(r#"[paragraph[strong["a    b"]]]"#),
        Some(r#"[strong["a    b"]]"#),
    ),
    (
        "a\u{c}b **c**",
        Some(r#"[paragraph["ab " strong["c"]]]"#),
        Some(r#"["ab " strong["c"]]"#),
    ),
    (
        "# head\r\n> quote\r\n",
        Some(r#"[heading{level=1}["head"] blockQuote[paragraph["quote"]]]"#),
        Some(r##"["# head\n" "> quote\n"]"##),
    ),
    (
        ">\t**x**",
        Some(r#"[blockQuote[paragraph["   " strong["x"]]]]"#),
        Some(r#"[">    " strong["x"]]"#),
    ),
    (
        "😀 **x**",
        Some(r#"[paragraph["😀 " strong["x"]]]"#),
        Some(r#"["😀 " strong["x"]]"#),
    ),
    (
        "👨\u{200d}👩\u{200d}👧 `c`",
        Some(r#"[paragraph["👨‍👩‍👧 " inlineCode"c"]]"#),
        Some(r#"["👨‍👩‍👧 " inlineCode"c"]"#),
    ),
    (
        "𝒳 [l](http://a.b)",
        Some(r#"[paragraph["𝒳 " link{target="http://a.b" title=undefined}["l"]]]"#),
        Some(r#"["𝒳 " link{target="http://a.b" title=undefined}["l"]]"#),
    ),
    (" ", Some(r#"[paragraph[" "]]"#), Some(r#"[" "]"#)),
    ("\n\n\n", Some(r#"[newline]"#), Some(r#"["\n" "\n\n"]"#)),
    ("", None, None),
    (
        "a\n\n\n\nb",
        Some(r#"[paragraph["a"] paragraph["b"]]"#),
        Some(r#"["a" "\n" "\n" "\n\nb"]"#),
    ),
    (
        "> quote\n```\ncode\n```\n# head\ntext",
        Some(
            r#"[blockQuote[paragraph["quote"]] codeBlock{lang=undefined onImageClick=fn:openImage}"code" heading{level=1}["head"] paragraph["text"]]"#,
        ),
        Some(r##"["> quote\n" inlineCode"\ncode\n" "\n" "# head\ntext"]"##),
    ),
    (
        "```\nx```",
        Some(r#"[codeBlock{lang=undefined onImageClick=fn:openImage}"x"]"#),
        Some(r#"[inlineCode"\nx"]"#),
    ),
    (
        "~~~\ntilde\n~~~",
        Some(r#"[codeBlock{lang=undefined onImageClick=fn:openImage}"tilde"]"#),
        Some(r#"["~" "~" "~\ntilde\n" "~" "~" "~"]"#),
    ),
    (
        "> ```\n> in quote\n> ```",
        Some(r#"[blockQuote[codeBlock{lang=undefined onImageClick=fn:openImage}"in quote"]]"#),
        Some(r#"["> " inlineCode"\n> in quote\n> "]"#),
    ),
    (
        "**multi\nline**",
        Some(r#"[paragraph[strong["multi\nline"]]]"#),
        Some(r#"[strong["multi\nline"]]"#),
    ),
    (
        "[a](a)",
        Some(r#"[paragraph[link{target="a" title=undefined}["a"]]]"#),
        Some(r#"[link{target="a" title=undefined}["a"]]"#),
    ),
    (
        "`` `x` ``",
        Some(r#"[paragraph[inlineCode"`x`"]]"#),
        Some(r#"[inlineCode"`x`"]"#),
    ),
    (
        "_a_b_",
        Some(r#"[paragraph["_a" em["b"]]]"#),
        Some(r#"["_a" em["b"]]"#),
    ),
    (
        "trailing spaces  ",
        Some(r#"[paragraph["trailing spaces  "]]"#),
        Some(r#"["trailing spaces  "]"#),
    ),
    (
        "\\# not heading",
        Some(r##"[paragraph["#" " not heading"]]"##),
        Some(r##"["#" " not heading"]"##),
    ),
    (
        "\\> not quote",
        Some(r#"[paragraph[">" " not quote"]]"#),
        Some(r#"[">" " not quote"]"#),
    ),
    (
        "1. list\n2. items",
        Some(r#"[paragraph["1" ". list\n2" ". items"]]"#),
        Some(r#"["1" ". list\n2" ". items"]"#),
    ),
    (
        "- dash list",
        Some(r#"[paragraph["- dash list"]]"#),
        Some(r#"["- dash list"]"#),
    ),
    (
        "---",
        Some(r#"[paragraph["-" "-" "-"]]"#),
        Some(r#"["-" "-" "-"]"#),
    ),
    (
        "Setext\n===",
        Some(r#"[paragraph["Setext\n" "=" "=" "="]]"#),
        Some(r#"["Setext\n" "=" "=" "="]"#),
    ),
    (
        "![img](http://a.b/c.png)",
        Some(r#"[paragraph["!" link{target="http://a.b/c.png" title=undefined}["img"]]]"#),
        Some(r#"["!" link{target="http://a.b/c.png" title=undefined}["img"]]"#),
    ),
];
