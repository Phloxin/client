//! C++: what it adds to C.

use crate::Class;
use crate::scan::Scanner;

pub(crate) fn scan(s: &mut Scanner) {
    crate::c::run(s, true);
}

/// `R"delim(...)delim"`, from its quote. The delimiter is at most 16 bytes.
pub(crate) fn raw_string(s: &mut Scanner, start: usize) {
    let open = s.pos + 1;
    let Some(paren) = (open..open + 17).find(|&i| s.at(i) == b'(') else {
        s.string_from(start);
        return;
    };
    let delimiter = &s.bytes[open..paren];
    let mut at = paren + 1;
    while at < s.bytes.len() {
        if s.bytes[at] == b')'
            && s.bytes[at + 1..].starts_with(delimiter)
            && s.at(at + 1 + delimiter.len()) == b'"'
        {
            at += delimiter.len() + 2;
            break;
        }
        at += 1;
    }
    s.pos = at.min(s.bytes.len());
    s.push_from(start, Class::String);
}

/// Words that mean something in C++ and not in C.
pub(crate) fn reserved(w: &str) -> Option<Class> {
    Some(match w {
        "alignas" | "alignof" | "asm" | "auto" | "catch" | "class" | "co_await" | "co_return"
        | "co_yield" | "concept" | "const_cast" | "consteval" | "constexpr" | "constinit"
        | "decltype" | "delete" | "dynamic_cast" | "explicit" | "export" | "final" | "friend"
        | "mutable" | "namespace" | "new" | "noexcept" | "operator" | "override" | "private"
        | "protected" | "public" | "reinterpret_cast" | "requires" | "static_assert"
        | "static_cast" | "template" | "this" | "thread_local" | "throw" | "try" | "typeid"
        | "typename" | "using" | "virtual" | "and" | "not" | "or" => Class::Keyword,
        "char8_t" | "char16_t" | "char32_t" | "wchar_t" => Class::Type,
        "nullptr" => Class::Literal,
        "cin" | "cout" | "cerr" | "clog" | "endl" => Class::Builtin,
        _ => return None,
    })
}
