//! The suggestion list above the input box: commands while typing `/word`, and emotes while
//! typing `:word` in a Twitch channel.

use crate::gfx::Rect;
use schwaetz_core::commands::CommandEntry;
use schwaetz_core::emotes::EmoteEntry;
use std::ops::Range;

/// Space between the list's border and its rows.
pub const PADDING: f32 = 4.0;
/// Where a command row's text starts in the row.
pub const COMMAND_INSET: f32 = 10.0;
/// Where an emote row's picture starts in the row.
pub const EMOTE_INSET: f32 = 8.0;
/// Most command rows shown at once (a lone `/` lists every command).
const MAX_COMMAND_ROWS: f32 = 10.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Command,
    Emote,
}

/// The word being completed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Word {
    pub kind: Kind,
    /// Bytes of the input to replace, starting with the `/` or `:`.
    pub range: Range<usize>,
}

impl Word {
    /// The completable word at the caret: the `/command` starting the caret's line, or the part
    /// before the caret of a `:word` with at least one letter or digit.
    pub fn at(text: &str, cursor: usize) -> Option<Word> {
        let cursor = cursor.min(text.len());
        Self::command_at(text, cursor).or_else(|| Self::emote_at(&text[..cursor]))
    }

    fn command_at(text: &str, cursor: usize) -> Option<Word> {
        let start = text[..cursor].rfind('\n').map_or(0, |i| i + 1);
        // `//` starts a message.
        let name = text[start..].strip_prefix('/').filter(|r| !r.starts_with('/'))?;
        let end = start + 1 + name.find(char::is_whitespace).unwrap_or(name.len());
        (start < cursor && cursor <= end).then_some(Word { kind: Kind::Command, range: start..end })
    }

    fn emote_at(before: &str) -> Option<Word> {
        let is_name = |c: char| c.is_alphanumeric() || c == '_';
        let start = before.trim_end_matches(is_name).strip_suffix(':')?.len();
        let opens_word = before[..start].chars().next_back().is_none_or(char::is_whitespace);
        (start + 1 < before.len() && opens_word).then_some(Word { kind: Kind::Emote, range: start..before.len() })
    }

    /// The word without its `/` or `:`.
    pub fn query<'a>(&self, text: &'a str) -> &'a str {
        &text[self.range.start + 1..self.range.end]
    }

    /// The input with the word replaced, followed by a space, and the caret behind that.
    pub fn replace(&self, text: &str, with: &str) -> (String, usize) {
        let (before, rest) = (&text[..self.range.start], &text[self.range.end..]);
        let space = if rest.starts_with(' ') { "" } else { " " };
        (format!("{before}{with}{space}{rest}"), before.len() + with.len() + 1)
    }
}

pub enum Items {
    Commands(Vec<CommandEntry>),
    Emotes(Vec<EmoteEntry>),
}

impl Items {
    pub fn len(&self) -> usize {
        match self {
            Items::Commands(c) => c.len(),
            Items::Emotes(e) => e.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn name(&self, i: usize) -> Option<&str> {
        match self {
            Items::Commands(c) => c.get(i).map(|c| c.name.as_str()),
            Items::Emotes(e) => e.get(i).map(|e| e.name.as_str()),
        }
    }

    /// What choosing a row puts into the input.
    pub fn insertion(&self, i: usize) -> Option<String> {
        match self {
            Items::Commands(_) => self.name(i).map(|n| format!("/{n}")),
            Items::Emotes(_) => self.name(i).map(str::to_owned),
        }
    }
}

pub struct Completion {
    pub word: Word,
    pub query: String,
    pub items: Items,
    pub selected: usize,
    /// The selection was moved with the keyboard: Enter means the selected row, even when the
    /// typed word is a command by itself.
    pub moved: bool,
    pub scroll: f32,
    /// Where the list was drawn (for the mouse).
    pub rect: Rect,
    /// Width of the column with the commands and their parameters, once measured.
    pub usage_w: Option<f32>,
}

impl Completion {
    pub fn new(word: Word, query: String, items: Items) -> Completion {
        Completion { word, query, items, selected: 0, moved: false, scroll: 0.0, rect: Rect::default(), usage_w: None }
    }

    /// Stays on the row selected in `old`, a list for the same word from before its items changed.
    pub fn keep_selection(&mut self, old: &Completion) {
        let Some(name) = old.items.name(old.selected) else { return };
        self.selected = (0..self.items.len()).find(|&i| self.items.name(i) == Some(name)).unwrap_or(0);
        self.moved = old.moved;
        self.scroll = old.scroll;
    }

    pub fn row_height(&self) -> f32 {
        match self.items {
            Items::Commands(_) => 26.0,
            Items::Emotes(_) => 32.0,
        }
    }

    /// How far right of the list's edge its rows' content starts.
    pub fn content_x(&self) -> f32 {
        PADDING
            + match self.items {
                Items::Commands(_) => COMMAND_INSET,
                Items::Emotes(_) => EMOTE_INSET,
            }
    }

    pub fn content_height(&self) -> f32 {
        self.items.len() as f32 * self.row_height()
    }

    /// Places the list, at most `max_h` tall.
    pub fn place(&mut self, x: f32, bottom: f32, w: f32, max_h: f32) {
        let max_h = match self.items {
            Items::Commands(_) => max_h.min(MAX_COMMAND_ROWS * self.row_height() + 2.0 * PADDING),
            Items::Emotes(_) => max_h,
        };
        let h = (self.content_height() + 2.0 * PADDING).min(max_h.max(self.row_height() + 2.0 * PADDING));
        self.rect = Rect::new(x, bottom - h, w, h);
        self.scroll_by(0.0);
    }

    pub fn scroll_by(&mut self, dy: f32) {
        let max = (self.content_height() + 2.0 * PADDING - self.rect.h).max(0.0);
        self.scroll = (self.scroll + dy).clamp(0.0, max);
    }

    /// The row under a point.
    pub fn row_at(&self, x: f32, y: f32) -> Option<usize> {
        let inner = self.rect.inset(0.0, PADDING);
        if !inner.contains(x, y) {
            return None;
        }
        let i = ((y - inner.y + self.scroll) / self.row_height()) as usize;
        (i < self.items.len()).then_some(i)
    }

    /// Selects a row with the keyboard and scrolls it into view.
    pub fn select(&mut self, i: usize) {
        self.selected = i;
        self.moved = true;
        let row = self.row_height();
        let top = i as f32 * row;
        let view = (self.rect.h - 2.0 * PADDING).max(row);
        if top < self.scroll {
            self.scroll = top;
        } else if top + row > self.scroll + view {
            self.scroll = top + row - view;
        }
    }

    /// Rows a Page Up or Page Down moves by.
    pub fn page(&self) -> usize {
        ((self.rect.h / self.row_height()) as usize).max(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(text: &str, cursor: usize) -> Option<(Kind, &str)> {
        Word::at(text, cursor).map(|w| (w.kind, w.query(text)))
    }

    #[test]
    fn commands_are_the_first_word_of_a_line() {
        assert_eq!(word("/", 1), Some((Kind::Command, "")));
        assert_eq!(word("/jo", 3), Some((Kind::Command, "jo")));
        assert_eq!(word("/join #c", 3), Some((Kind::Command, "join")), "the whole word, wherever the caret is in it");
        assert_eq!(word("/join #c", 5), Some((Kind::Command, "join")));
        assert_eq!(word("/join #c", 6), None, "typing parameters");
        assert_eq!(word("/jo", 0), None, "caret before the slash");
        assert_eq!(word("//jo", 4), None, "a message");
        assert_eq!(word("hi /jo", 6), None);
        assert_eq!(word("/me hi\n/jo", 10), Some((Kind::Command, "jo")));
        assert_eq!(word("/me hi\n/jo", 7), None);
    }

    #[test]
    fn emotes_are_colon_words_before_the_caret() {
        assert_eq!(word(":Kap", 4), Some((Kind::Emote, "Kap")));
        assert_eq!(word("hi :Kappa", 6), Some((Kind::Emote, "Ka")));
        assert_eq!(word("/me :Kap", 8), Some((Kind::Emote, "Kap")));
        assert_eq!(word("ü :ö_1", "ü :ö_1".len()), Some((Kind::Emote, "ö_1")));
        assert_eq!(word("hi :", 4), None);
        assert_eq!(word("12:30", 5), None);
        assert_eq!(word("hi", 2), None);
    }

    #[test]
    fn choosing_replaces_the_word_and_leaves_one_space() {
        let accept = |text: &str, cursor, with: &str| Word::at(text, cursor).unwrap().replace(text, with);
        assert_eq!(accept("/jo", 3, "/join"), ("/join ".to_owned(), 6));
        assert_eq!(accept("/jo #c", 2, "/join"), ("/join #c".to_owned(), 6));
        assert_eq!(accept("hi :Ka you", 6, "Kappa"), ("hi Kappa you".to_owned(), 9));
        assert_eq!(accept("hi :Ka", 6, "Kappa"), ("hi Kappa ".to_owned(), 9));
    }

    #[test]
    fn long_lists_scroll_with_the_selection() {
        let entry = |i: usize| CommandEntry { name: format!("c{i}"), params: String::new(), help: String::new() };
        let items = Items::Commands((0..30).map(entry).collect());
        let mut c = Completion::new(Word::at("/c", 2).unwrap(), "c".into(), items);
        c.place(0.0, 500.0, 400.0, 480.0);
        assert_eq!(c.rect, Rect::new(0.0, 232.0, 400.0, 268.0), "ten rows");
        assert_eq!(c.row_at(10.0, 237.0), Some(0));
        c.select(29);
        assert_eq!(c.scroll, 20.0 * 26.0);
        assert_eq!(c.row_at(10.0, 495.0), Some(29));
        c.select(0);
        assert_eq!(c.scroll, 0.0);
    }
}
