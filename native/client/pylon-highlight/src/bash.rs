use crate::Class;
use crate::scan::{Scanner, is_word, is_word_start};

/// What to go back to when a `)` closes.
enum Frame {
    /// The command substitution came from inside a double-quoted string.
    Quoted,
    /// Inside `$(`, with this many further parentheses open.
    Substitution(u32),
}

struct Heredoc<'a> {
    end: &'a str,
    /// `<<-` lets the closing line be indented with tabs.
    tabs: bool,
}

struct Shell<'a> {
    frames: Vec<Frame>,
    heredocs: Vec<Heredoc<'a>>,
    /// The next word is the command being run.
    command: bool,
    /// After `for`, `case` or `select`, where `in` is a keyword.
    awaiting_in: bool,
    /// After `function`, where the next word is the name.
    naming: bool,
    /// How many `case` statements are open, where `)` ends a pattern.
    cases: u32,
}

pub(crate) fn scan(s: &mut Scanner) {
    let mut sh = Shell {
        frames: Vec::new(),
        heredocs: Vec::new(),
        command: true,
        awaiting_in: false,
        naming: false,
        cases: 0,
    };
    if s.starts("#!") {
        s.line_comment(Class::Meta);
    }
    while !s.done() {
        let b = s.cur();
        let start = s.pos;
        match b {
            b'\n' => {
                s.pos += 1;
                sh.command = true;
                if !sh.heredocs.is_empty() {
                    heredoc_bodies(s, &mut sh.heredocs);
                }
            }
            b' ' | b'\t' | b'\r' => s.pos += 1,
            b'#' if matches!(
                s.before(),
                0 | b' ' | b'\t' | b'\n' | b';' | b'|' | b'&' | b'('
            ) =>
            {
                s.line_comment(Class::Comment)
            }
            b'\\' => s.skip_escape(),
            b'\'' => {
                s.pos += 1;
                s.skip_quoted(b'\'', false);
                s.push_from(start, Class::String);
                sh.command = false;
            }
            b'"' => {
                s.pos += 1;
                sh.command = false;
                double_quoted(s, start, &mut sh);
            }
            b'$' if s.peek(1) == b'(' => {
                s.pos += 2;
                sh.frames.push(Frame::Substitution(0));
                sh.command = true;
            }
            b'$' => {
                if !dollar(s) {
                    s.pos += 1;
                }
                sh.command = false;
            }
            b';' | b'|' | b'&' | b'`' | b'{' | b'}' => {
                s.pos += 1;
                sh.command = true;
            }
            b'(' => {
                if let Some(Frame::Substitution(depth)) = sh.frames.last_mut() {
                    *depth += 1;
                }
                s.pos += 1;
                sh.command = true;
            }
            b')' => {
                s.pos += 1;
                sh.command = true;
                match sh.frames.last_mut() {
                    Some(Frame::Substitution(0)) => {
                        sh.frames.pop();
                        sh.command = false;
                        if matches!(sh.frames.last(), Some(Frame::Quoted)) {
                            sh.frames.pop();
                            double_quoted(s, s.pos, &mut sh);
                        }
                    }
                    Some(Frame::Substitution(depth)) => *depth -= 1,
                    _ => {}
                }
            }
            b'<' if s.starts("<<<") => s.pos += 3,
            b'<' if s.starts("<<") => heredoc_start(s, &mut sh.heredocs),
            b'<' | b'>' | b'=' => s.pos += 1,
            _ => word(s, &mut sh),
        }
    }
}

fn ends_word(b: u8) -> bool {
    b" \t\r\n;|&()<>\"'$`\\={}".contains(&b)
}

fn word(s: &mut Scanner, sh: &mut Shell) {
    let start = s.pos;
    let value = s.before() == b'=';
    while !s.done() && !ends_word(s.cur()) {
        s.pos += 1;
    }
    let w = &s.src[start..s.pos];
    // An assignment before a command leaves the next word a command.
    if value || s.cur() == b'=' {
        return;
    }
    if sh.naming {
        sh.naming = false;
        sh.command = true;
        s.push_from(start, Class::Title);
        return;
    }
    let next = s.after_blanks(s.pos);
    if s.at(next) == b'(' && s.at(s.after_blanks(next + 1)) == b')' {
        s.push_from(start, Class::Title);
        return;
    }
    if w == "in" && sh.awaiting_in {
        sh.awaiting_in = false;
        sh.command = false;
        s.push_from(start, Class::Keyword);
        return;
    }
    if matches!(w, "true" | "false") {
        s.push_from(start, Class::Literal);
        sh.command = false;
        return;
    }
    let command = std::mem::replace(&mut sh.command, false);
    // A word before `)` may be a case pattern.
    if !command || (sh.cases > 0 && s.cur() == b')') {
        return;
    }
    match w {
        "if" | "then" | "else" | "elif" | "fi" | "while" | "until" | "do" | "done" | "time"
        | "coproc" => {
            sh.command = true;
            s.push_from(start, Class::Keyword);
        }
        "for" | "case" | "select" => {
            sh.awaiting_in = true;
            sh.cases += u32::from(w == "case");
            s.push_from(start, Class::Keyword);
        }
        "esac" => {
            sh.cases = sh.cases.saturating_sub(1);
            s.push_from(start, Class::Keyword);
        }
        "function" => {
            sh.naming = true;
            s.push_from(start, Class::Keyword);
        }
        "!" => sh.command = true,
        _ if is_builtin(w) => {
            sh.command = matches!(w, "sudo" | "exec" | "command" | "builtin" | "nohup");
            s.push_from(start, Class::Builtin);
        }
        _ => {}
    }
}

fn is_builtin(w: &str) -> bool {
    matches!(
        w,
        "alias"
            | "bg"
            | "bind"
            | "break"
            | "builtin"
            | "caller"
            | "cd"
            | "command"
            | "compgen"
            | "complete"
            | "continue"
            | "declare"
            | "dirs"
            | "disown"
            | "echo"
            | "enable"
            | "eval"
            | "exec"
            | "exit"
            | "export"
            | "fc"
            | "fg"
            | "getopts"
            | "hash"
            | "help"
            | "history"
            | "jobs"
            | "kill"
            | "let"
            | "local"
            | "logout"
            | "mapfile"
            | "popd"
            | "printf"
            | "pushd"
            | "pwd"
            | "read"
            | "readarray"
            | "readonly"
            | "return"
            | "set"
            | "shift"
            | "shopt"
            | "source"
            | "suspend"
            | "test"
            | "times"
            | "trap"
            | "type"
            | "typeset"
            | "ulimit"
            | "umask"
            | "unalias"
            | "unset"
            | "wait"
            | "cat"
            | "chmod"
            | "chown"
            | "cp"
            | "cut"
            | "date"
            | "dd"
            | "df"
            | "dirname"
            | "basename"
            | "du"
            | "env"
            | "head"
            | "ln"
            | "ls"
            | "mkdir"
            | "mktemp"
            | "mv"
            | "nohup"
            | "readlink"
            | "realpath"
            | "rm"
            | "rmdir"
            | "sed"
            | "seq"
            | "sleep"
            | "sort"
            | "stat"
            | "sudo"
            | "tail"
            | "tee"
            | "touch"
            | "tr"
            | "uname"
            | "uniq"
            | "wc"
            | "whoami"
            | "yes"
    )
}

/// A variable or `$'...'` string at the `$` here. False if it is neither.
fn dollar(s: &mut Scanner) -> bool {
    let start = s.pos;
    match s.peek(1) {
        b'\'' => {
            s.pos += 1;
            s.string_from(start);
            return true;
        }
        b'{' => {
            s.pos += 2;
            let mut depth = 0u32;
            while !s.done() && s.cur() != b'\n' {
                match s.cur() {
                    b'{' => depth += 1,
                    b'}' if depth == 0 => {
                        s.pos += 1;
                        break;
                    }
                    b'}' => depth -= 1,
                    _ => {}
                }
                s.pos += 1;
            }
        }
        b'@' | b'#' | b'?' | b'$' | b'!' | b'*' | b'-' => s.pos += 2,
        b if b.is_ascii_digit() => s.pos += 2,
        b if is_word_start(b) => {
            s.pos += 1;
            s.word(b"");
        }
        _ => return false,
    }
    s.push_from(start, Class::Variable);
    true
}

/// The inside of a double-quoted string, up to its end or its next command
/// substitution. Variables inside it are their own tokens.
fn double_quoted(s: &mut Scanner, mut start: usize, sh: &mut Shell) {
    while !s.done() {
        match s.cur() {
            b'\\' => s.skip_escape(),
            b'"' => {
                s.pos += 1;
                break;
            }
            b'$' if s.peek(1) == b'(' => {
                s.push_from(start, Class::String);
                s.pos += 2;
                sh.frames.push(Frame::Quoted);
                sh.frames.push(Frame::Substitution(0));
                sh.command = true;
                return;
            }
            b'$' if s.peek(1) != b'\'' => {
                let next = s.peek(1);
                if next == b'{' || is_word(next) || b"@#?$!*-".contains(&next) {
                    s.push_from(start, Class::String);
                    dollar(s);
                    start = s.pos;
                } else {
                    s.pos += 1;
                }
            }
            _ => s.pos += 1,
        }
    }
    s.push_from(start, Class::String);
}

/// `<<WORD`: notes the delimiter; the body starts on the next line.
fn heredoc_start<'a>(s: &mut Scanner<'a>, heredocs: &mut Vec<Heredoc<'a>>) {
    s.pos += 2;
    let tabs = s.cur() == b'-';
    if tabs {
        s.pos += 1;
    }
    let mut at = s.after_blanks(s.pos);
    let start = at;
    let quote = s.at(at);
    let quoted = matches!(quote, b'\'' | b'"');
    if quoted || quote == b'\\' {
        at += 1;
    }
    if !is_word_start(s.at(at)) {
        return;
    }
    let name = at;
    while is_word(s.at(at)) || s.at(at) == b'-' {
        at += 1;
    }
    let end = &s.src[name..at];
    if quoted {
        if s.at(at) != quote {
            return;
        }
        at += 1;
    }
    // `$((a << b))` is a shift.
    if s.at(s.after_blanks(at)) == b')' {
        return;
    }
    s.pos = at;
    s.push_from(start, Class::String);
    heredocs.push(Heredoc { end, tabs });
}

/// The bodies of the heredocs opened on the line just ended.
fn heredoc_bodies(s: &mut Scanner, heredocs: &mut Vec<Heredoc>) {
    for (index, doc) in heredocs.drain(..).enumerate() {
        if index > 0 && s.cur() == b'\n' {
            s.pos += 1;
        }
        let start = s.pos;
        while !s.done() {
            let end = s.line_end(s.pos);
            let mut line = s.src[s.pos..end].trim_end_matches('\r');
            if doc.tabs {
                line = line.trim_start_matches('\t');
            }
            if line == doc.end {
                s.pos = end;
                break;
            }
            s.pos = (end + 1).min(s.bytes.len());
        }
        s.push_from(start, Class::String);
    }
}
