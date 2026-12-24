//! The colours of code, those of GitHub's dark theme: in messages, in the file viewer, wherever code is
//! drawn.

use gpui::{Hsla, rgb};
use pylon_highlight::Class;

const PLAIN: u32 = 0xc9d1d9;

/// Code that no class colours.
pub(crate) fn plain() -> Hsla {
    rgb(PLAIN).into()
}

pub(crate) fn of_class(class: Class) -> Hsla {
    let hex = match class {
        Class::Keyword | Class::Type => 0xff7b72,
        Class::Title => 0xd2a8ff,
        Class::Literal
        | Class::Number
        | Class::Meta
        | Class::Variable
        | Class::Attribute
        | Class::Operator
        | Class::SelectorClass
        | Class::SelectorId
        | Class::SelectorAttr => 0x79c0ff,
        Class::String | Class::Regexp => 0xa5d6ff,
        Class::Builtin | Class::Symbol => 0xffa657,
        Class::Comment | Class::Code => 0x8b949e,
        Class::Name | Class::Quote | Class::SelectorTag | Class::SelectorPseudo => 0x7ee787,
        Class::Section => 0x1f6feb,
        Class::Bullet => 0xf2cc60,
        Class::Strong | Class::Emphasis => PLAIN,
    };
    rgb(hex).into()
}
