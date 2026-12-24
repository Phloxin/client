//! TypeScript: JavaScript with the type words, decorators and `!` after a value.

use crate::scan::Scanner;

pub(crate) fn scan(s: &mut Scanner) {
    crate::javascript::run(s, true);
}
