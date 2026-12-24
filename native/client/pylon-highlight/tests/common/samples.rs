//! A source per language that uses most of what its scanner knows.

use pylon_highlight::Language;

pub fn sample(language: Language) -> &'static str {
    match language {
        Language::JavaScript => {
            r##"#!/usr/bin/env node
import x from 'mod'; // line é
/** block 🎉 */ export class Foo extends Bar { static m(a = 1_000.5e-3) { return this.a?.b ?? null } }
const re = /ab\/c[/]+/gi, t = `hi ${name + { k: `in ${1}` }.k} \` x`, v = a / b / c;
return <div id="a">it's {x}</div>; if (a < b && c > d) i++ / 2; o = { key: 1, "k2": fn(2) };
"##
        }
        Language::TypeScript => {
            r#"interface Foo<T> extends Bar { readonly a?: string; b: number[] }
type X = keyof typeof y | never; enum E { A = 1 }
@Component({ sel: 'x' }) export class A implements I { private p: Map<string, boolean>; }
let v = x! as unknown; const f = <T,>(a: T): asserts a is object => `${a}`;
"#
        }
        Language::Python => {
            r#"#!/usr/bin/python
@decorator.x(1)
class Foo(Base):
    """Doc é
    string"""
    def m(self, a: int = 0x1F) -> None:
        print(f"v={a!r:>10} {d['x']} {{}} {f'{a}'}", rb'\x00', 1.5e-3j, ...)  # c
match x:
    case _: pass
x = '''t''' "\"" 'é🎉'
"#
        }
        Language::Json => {
            r#"// c
{ "a": "s\n\u00e9 é", "b": -1.5e+3, "c": [true, false, null], /* x */ "d": {} }
"#
        }
        Language::Bash => {
            r#"#!/bin/bash
# comment é
export PATH="$HOME/bin:${PATH:-x}" N=1
if [[ -n $1 && "$(cmd "a b" `date`)" == 'lit' ]]; then echo "n=$((N+1)) \" 🎉"; fi
for f in *.txt; do cat <<-EOF > out
	hello $USER $(x)
	EOF
done
cat <<'END' <<< $'a\'b'
raw $NOT
END
function foo() { case $x in a) ls ;; esac; echo ${#arr[@]} $? $$ a#b; }
"#
        }
        Language::Css => {
            r##"/* c é */
@media screen and (max-width: 600px) { a:hover::after, .cls > #id[href^="x"] { color: #fff !important; } }
:root { --my-var: -1.5em; }
div { background: url(img.png) rgb(0, 0, 0); font-family: "A 🎉", sans-serif; &:focus { width: calc(100% - var(--my-var)) } }
@keyframes k { from { opacity: 0 } 50% {opacity: .5} }
@import url("x.css");
"##
        }
        Language::Xml => {
            r#"<?xml version="1.0"?>
<!DOCTYPE html>
<!-- comment é -->
<html lang='en' data-x=y disabled><head><style>body { color: red; content: "é" }</style>
<script type="module">const a = "</b>"; // 🎉</script></head>
<body><br/> &amp; &#x27; a < b <![CDATA[ x<y ]]><svg:rect a="b"/></body></html>
"#
        }
        Language::Rust => {
            r##"//! doc é
/* outer /* nested */ still */
#[derive(Debug)] #![cfg(x = "]")]
pub struct Foo<'a> { x: &'a str, y: Vec<u8> }
impl<T> Foo<T> { fn new() -> Self { let c = '🎉'; let q = '\''; let r = r#"raw "q" "#; let bs = br"\x" b"\"" b'\n';
let v = 1_000u32 + 0xFF + 2.5f64; println!("{}", v); 'outer: loop { break 'outer; } } }
macro_rules! m { ($(#[$a:meta])*) => {}; } mod r#type;
"##
        }
        Language::Go => {
            r#"// c é
package main
type S struct { a int `json:"a"`; b []string }
func (s *S) M(x ...any) (int, error) { var r rune = '\n'; _ = 0x1p-2 + 1.5i; return len("🎉"), nil } /* b */
"#
        }
        Language::Java => {
            r#"// c é
/** doc */
@Override public final class Foo<T extends Comparable<T>> extends Bar {
  private static final long X = 100_000L; char c = '\''; String s = """
    text "q" 🎉""";
  public List<String> get(int[] a) throws Exception { return new ArrayList<>(); }
}
"#
        }
        Language::C => {
            r#"#include <stdio.h>
#define MAX(a,b) \
  ((a)>(b)?(a):(b)) // c é
#error don't
/* block */
static const unsigned long long big = 0xFFULL; char c = '\x41'; const char *s = "a\"b" L"w" u8"🎉";
int main(int argc, char **argv) { printf("%d\n", sizeof(int)); return p->size == NULL; }
"#
        }
        Language::Cpp => {
            r#"#include <vector>
template <typename T> class Foo : public Bar { public: virtual ~Foo() override = default; };
auto s = R"x(raw )" still é)x"; int n = 1'000'000; std::vector<std::string> v; new Foo(); // 🎉
"#
        }
        Language::CSharp => {
            r##"#region é
/// <summary>doc</summary>
[Serializable] public sealed partial class Foo<T> : Bar where T : class {
  public string Name { get; private set; } = @"c:\x ""q"""; var s = $"hi {name,5:N2} {{x}} {$"{y}"}";
  var r = """raw "x" 🎉"""; async Task<int> M(params int[] a) => await Task.FromResult(a?.Length ?? 0); char c = 'x';
} namespace N.M;
"##
        }
        Language::Sql => {
            r#"-- c é
/* b */
SELECT DISTINCT u.id, COUNT(*) AS n, 'it''s 🎉' FROM "users" u LEFT JOIN `t` ON t.id = u.id WHERE a <> 1.5;
CREATE TABLE t (id INTEGER PRIMARY KEY, name VARCHAR(20) DEFAULT 'a', f boolean DEFAULT TRUE);
"#
        }
        Language::Markdown => {
            r#"# Title *em* é
Setext
======
Some **bold** and __bold__ and *it* and _it_ and `code` ``a`b`` [text](http://x) ![img](u) <b>html</b>.
> quote **b**
- item 🎉 *x
1. one
***
```js
var a = 1
```

    indented code
[ref]: http://x "t"
[a][ref] \* snake_case_name
"#
        }
        Language::Yaml => {
            r#"# c é
%YAML 1.2
---
name: "q\n" # trailing
'k 2': 'it''s 🎉'
list:
  - &anc a plain scalar
  - *anc
  - !!str 10
  - !tag {x: 1, y: [true, null, ~, 2.5e3, yes]}
block: |
  line: not key
  # not comment
folded: >- # c
  x
date: 2020-01-01T10:00:00Z
url: http://x:80/y#z
...
"#
        }
    }
}
