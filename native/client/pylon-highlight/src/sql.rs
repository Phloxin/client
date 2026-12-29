use crate::Class;
use crate::scan::{Numbers, Scanner, is_word_start};

pub(crate) fn scan(s: &mut Scanner) {
    while !s.done() {
        let b = s.cur();
        let start = s.pos;
        match b {
            b'-' if s.peek(1) == b'-' => s.line_comment(Class::Comment),
            b'/' if s.peek(1) == b'*' => s.block_comment(2, "*/"),
            b'\'' => {
                // A doubled quote reads as one string closing and the next
                // opening; joined here.
                s.pos += 1;
                s.skip_quoted(b'\'', false);
                while s.cur() == b'\'' {
                    s.pos += 1;
                    s.skip_quoted(b'\'', false);
                }
                s.push_from(start, Class::String);
            }
            // Quoted identifiers: names, whatever words they hold.
            b'"' | b'`' => {
                s.pos += 1;
                s.skip_quoted(b, false);
            }
            b'0'..=b'9' => s.number(Numbers::default()),
            b'.' if s.peek(1).is_ascii_digit() => s.number(Numbers::default()),
            b'=' | b'<' | b'>' | b'!' | b'+' | b'-' | b'*' | b'/' | b'%' => {
                s.pos += 1;
                while matches!(s.cur(), b'=' | b'<' | b'>') {
                    s.pos += 1;
                }
                s.push_from(start, Class::Operator);
            }
            _ if is_word_start(b) => {
                let w = s.word(b"$");
                if let Some(class) = reserved(w) {
                    let call = s.at(s.after_blanks(s.pos)) == b'(';
                    if class != Class::Builtin || call {
                        s.push_from(start, class);
                    }
                }
            }
            _ => s.pos += 1,
        }
    }
}

/// SQL words are the same in any letter case.
fn reserved(word: &str) -> Option<Class> {
    let mut lower = [0u8; 20];
    let lower = lower.get_mut(..word.len())?;
    lower.copy_from_slice(word.as_bytes());
    lower.make_ascii_lowercase();
    Some(match &*lower {
        b"add" | b"all" | b"alter" | b"analyze" | b"and" | b"any" | b"as" | b"asc" | b"begin"
        | b"between" | b"by" | b"cascade" | b"case" | b"cast" | b"check" | b"collate"
        | b"column" | b"commit" | b"conflict" | b"constraint" | b"create" | b"cross"
        | b"current" | b"database" | b"declare" | b"default" | b"delete" | b"desc"
        | b"distinct" | b"do" | b"drop" | b"else" | b"end" | b"except" | b"exists" | b"explain"
        | b"fetch" | b"filter" | b"following" | b"for" | b"foreign" | b"from" | b"full"
        | b"function" | b"grant" | b"group" | b"having" | b"if" | b"ilike" | b"in" | b"index"
        | b"inner" | b"insert" | b"intersect" | b"into" | b"is" | b"join" | b"key" | b"lateral"
        | b"left" | b"like" | b"limit" | b"natural" | b"not" | b"null" | b"nulls" | b"offset"
        | b"on" | b"or" | b"order" | b"outer" | b"over" | b"partition" | b"preceding"
        | b"primary" | b"procedure" | b"references" | b"rename" | b"replace" | b"restrict"
        | b"return" | b"returning" | b"returns" | b"revoke" | b"right" | b"rollback" | b"row"
        | b"rows" | b"schema" | b"select" | b"set" | b"table" | b"temp" | b"temporary"
        | b"then" | b"to" | b"transaction" | b"trigger" | b"truncate" | b"union" | b"unique"
        | b"update" | b"using" | b"values" | b"view" | b"when" | b"where" | b"window" | b"with" => {
            Class::Keyword
        }
        b"bigint" | b"bigserial" | b"binary" | b"blob" | b"bool" | b"boolean" | b"bytea"
        | b"char" | b"character" | b"date" | b"datetime" | b"decimal" | b"double" | b"float"
        | b"int" | b"integer" | b"interval" | b"json" | b"jsonb" | b"numeric" | b"real"
        | b"serial" | b"smallint" | b"text" | b"time" | b"timestamp" | b"timestamptz"
        | b"tinyint" | b"uuid" | b"varbinary" | b"varchar" => Class::Type,
        b"true" | b"false" | b"unknown" => Class::Literal,
        b"abs" | b"avg" | b"ceil" | b"coalesce" | b"concat" | b"count" | b"current_date"
        | b"current_timestamp" | b"date_trunc" | b"dense_rank" | b"extract" | b"floor"
        | b"greatest" | b"json_agg" | b"lag" | b"lead" | b"least" | b"length" | b"lower"
        | b"max" | b"min" | b"mod" | b"now" | b"nullif" | b"power" | b"rank" | b"round"
        | b"row_number" | b"sqrt" | b"string_agg" | b"substr" | b"substring" | b"sum" | b"trim"
        | b"upper" => Class::Builtin,
        _ => return None,
    })
}
