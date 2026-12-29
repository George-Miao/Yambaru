#[cfg(test)]
mod tests;

use std::sync::Arc;

use super::Trigger;

const QUERY_BYTES: usize = 96;

pub(in crate::session) struct GuideRow {
    pub keys: String,
    pub title: String,
    pub mode: &'static str,
    pub trigger: Trigger,
}

impl GuideRow {
    fn searchable(&self) -> String {
        let trigger = match self.trigger {
            Trigger::Press => "press",
            Trigger::Release => "release",
            Trigger::Repeat => "repeat",
        };
        let fields = [self.title.as_str(), self.keys.as_str(), self.mode, trigger];
        let mut text = String::with_capacity(fields.iter().map(|field| field.len() + 1).sum());
        for field in fields {
            fold(&mut text, field);
            text.push(' ');
        }
        text
    }
}

// Fold through both cases so that e.g. ß, ẞ and SS compare alike.
fn fold(out: &mut String, text: &str) {
    for ch in text.chars() {
        if ch.is_ascii() {
            out.push(ch.to_ascii_uppercase());
        } else {
            out.extend(ch.to_lowercase().flat_map(char::to_uppercase));
        }
    }
}

pub(in crate::session) struct Guide {
    rows: Arc<[GuideRow]>,
    search: Vec<String>,
    query: String,
    folded: String,
    matches: Vec<usize>,
    selected: usize,
}

impl Guide {
    pub(in crate::session) const PAGE: usize = 8;

    pub(in crate::session) fn new(rows: impl Into<Arc<[GuideRow]>>) -> Self {
        let rows = rows.into();
        Self {
            search: Vec::new(),
            matches: Vec::new(),
            rows,
            query: String::new(),
            folded: String::new(),
            selected: 0,
        }
    }

    pub(in crate::session) fn query(&self) -> &str {
        &self.query
    }

    pub(in crate::session) fn len(&self) -> usize {
        if self.query.is_empty() {
            self.rows.len()
        } else {
            self.matches.len()
        }
    }

    pub(in crate::session) fn selected(&self) -> usize {
        self.selected
    }

    pub(in crate::session) fn row(&self, index: usize) -> Option<&GuideRow> {
        if self.query.is_empty() {
            self.rows.get(index)
        } else {
            self.matches.get(index).map(|&i| &self.rows[i])
        }
    }

    pub(in crate::session) fn input(&mut self, code: u32, text: Option<char>) -> bool {
        let last = self.len().saturating_sub(1);
        let next = match code {
            102 => 0,
            103 => self.selected.saturating_sub(1),
            104 => self.selected.saturating_sub(Self::PAGE),
            107 => last,
            108 => (self.selected + 1).min(last),
            109 => (self.selected + Self::PAGE).min(last),
            _ => return self.edit(code, text),
        };
        let changed = self.selected != next;
        self.selected = next;
        changed
    }

    fn edit(&mut self, code: u32, text: Option<char>) -> bool {
        if code == 14 {
            if self.query.pop().is_none() {
                return false;
            }
        } else {
            let Some(ch) = text else {
                return false;
            };
            if ch.is_control() || self.query.len() + ch.len_utf8() > QUERY_BYTES {
                return false;
            }
            self.query.push(ch);
        }

        self.selected = 0;
        if self.query.is_empty() {
            return true;
        }
        // Command lists only page through the rows. Build a search index
        // only when shortcut help actually receives a query.
        if self.search.is_empty() {
            self.search
                .extend(self.rows.iter().map(GuideRow::searchable));
        }
        self.folded.clear();
        fold(&mut self.folded, &self.query);
        self.matches.clear();
        self.matches.extend(0..self.rows.len());
        for term in self.folded.split_whitespace() {
            self.matches.retain(|&i| self.search[i].contains(term));
        }
        true
    }
}
