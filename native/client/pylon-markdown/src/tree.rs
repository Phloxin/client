//! The parse tree.

/// One node. Text that sits next to other text stays in separate nodes: drawing them one after another
/// gives the line as it reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    Text(String),
    Paragraph(Vec<Node>),
    /// `level` is the number of `#`, 1 to 6. There are three heading sizes: 4 and up draw as 3.
    Heading {
        level: u8,
        content: Vec<Node>,
    },
    BlockQuote(Vec<Node>),
    /// `lang` is the fence's tag as written. A `mermaid` tag, in any case, is a diagram. `fenced` is false
    /// for a block made by indentation, which has no tag.
    CodeBlock {
        lang: Option<String>,
        code: String,
        fenced: bool,
    },
    Table(Table),
    /// Blank lines between blocks. Draws as nothing.
    Newline,
    Strong(Vec<Node>),
    Em(Vec<Node>),
    Underline(Vec<Node>),
    Strike(Vec<Node>),
    InlineCode(String),
    Link(Link),
    /// A hard line break (two or more spaces before the newline). A single newline inside a `Text` is a
    /// line break as well: text keeps its white space.
    Br,
    /// `<@id>`: the id's digits as written. The name is looked up when drawing, so a rename shows.
    Mention {
        id: String,
    },
    Everyone,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkKind {
    /// `[text](url "title")`.
    Text,
    /// A bare `http://` or `https://` address.
    Bare,
    /// `<scheme:/address>`.
    Angle,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub kind: LinkKind,
    /// Where the link goes, or `None` for an address that must never be opened (`javascript:`, `vbscript:`,
    /// `data:`, or a broken percent escape): such a link draws its text and opens nothing.
    pub target: Option<String>,
    pub title: Option<String>,
    pub content: Vec<Node>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    Right,
}

/// A table: a header row and body rows of cells, a cell being nodes. A `|` ends a cell unless it is escaped
/// (`\|`) or inside inline code or another construct, and one at either end of a row opens no cell. `align`
/// has one entry for each column of the separator line. A row is as long as it was written: it may have fewer
/// cells than `align`, or more, and an empty cell has no nodes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table {
    pub header: Vec<Vec<Node>>,
    pub align: Vec<Option<Align>>,
    pub rows: Vec<Vec<Vec<Node>>>,
}
