#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    Normal,
    Bold,
    Dim,
    Selected,
    Good,
    Warning,
    Bad,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    pub text: String,
    pub style: Style,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Line {
    pub spans: Vec<Span>,
}

impl Line {
    #[must_use]
    pub fn plain(text: impl Into<String>) -> Self {
        Self::styled(text, Style::Normal)
    }

    #[must_use]
    pub fn styled(text: impl Into<String>, style: Style) -> Self {
        Self { spans: vec![Span { text: text.into(), style }] }
    }

    #[must_use]
    pub fn then(mut self, text: impl Into<String>, style: Style) -> Self {
        self.spans.push(Span { text: text.into(), style });
        self
    }

    #[must_use]
    pub fn wrapped(text: &str, width: usize, style: Style) -> Vec<Self> {
        let mut lines = Vec::new();
        let mut current = String::new();
        for word in text.split_whitespace() {
            if !current.is_empty() && current.chars().count() + 1 + word.chars().count() > width {
                lines.push(Self::styled(std::mem::take(&mut current), style));
            }
            if !current.is_empty() {
                current.push(' ');
            }
            current.push_str(word);
        }
        if !current.is_empty() {
            lines.push(Self::styled(current, style));
        }
        lines
    }

    #[must_use]
    pub fn width(&self) -> usize {
        self.spans.iter().map(|span| span.text.chars().count()).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_messages_wrap_between_words() {
        let lines =
            Line::wrapped("the installation failed: mtools mformat said something long", 20, Style::Bad);
        let texts: Vec<String> = lines.iter().map(|line| line.spans[0].text.clone()).collect();
        assert_eq!(texts, ["the installation", "failed: mtools", "mformat said", "something long"]);
        assert!(lines.iter().all(|line| line.width() <= 20));
    }
}
