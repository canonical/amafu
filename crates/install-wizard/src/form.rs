use crate::keys::Key;
use crate::style::{Line, Style};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChoiceOption {
    pub text: String,
    pub is_enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Field {
    Choice { options: Vec<ChoiceOption>, selected: usize },
    Picks { options: Vec<ChoiceOption>, picked: Vec<bool>, cursor: usize },
    Cycle { label: String, options: Vec<String>, selected: usize },
    Text { label: String, value: String, width: usize, hint: String },
    Check { label: String, hint: String, is_checked: bool, is_locked: bool },
    Button { label: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Element {
    Line(Line),
    Field { id: &'static str, field: Field },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Stay,
    Submit,
    Pressed(&'static str),
    Back,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Form {
    pub elements: Vec<Element>,
    pub focus: usize,
}

const LABEL_WIDTH: usize = 13;

impl Form {
    #[must_use]
    pub fn new(elements: Vec<Element>) -> Self {
        let mut form = Self { elements, focus: 0 };
        form.focus = form.focusable().first().copied().unwrap_or(0);
        form
    }

    fn focusable(&self) -> Vec<usize> {
        self.elements
            .iter()
            .enumerate()
            .filter(|(_, element)| matches!(element, Element::Field { .. }))
            .map(|(index, _)| index)
            .collect()
    }

    fn move_focus(&mut self, forward: bool) {
        let focusable = self.focusable();
        let Some(position) = focusable.iter().position(|index| *index == self.focus) else {
            return;
        };
        let next = if forward {
            (position + 1) % focusable.len()
        } else {
            (position + focusable.len() - 1) % focusable.len()
        };
        self.focus = focusable[next];
    }

    fn focused(&mut self) -> Option<(&'static str, &mut Field)> {
        match self.elements.get_mut(self.focus) {
            Some(Element::Field { id, field }) => Some((*id, field)),
            _ => None,
        }
    }

    pub fn handle(&mut self, key: Key) -> Outcome {
        match key {
            Key::Tab => self.move_focus(true),
            Key::BackTab => self.move_focus(false),
            Key::Escape => return Outcome::Back,
            Key::Enter => {
                return match self.focused() {
                    Some((id, Field::Button { .. })) => Outcome::Pressed(id),
                    _ => Outcome::Submit,
                };
            }
            other => self.edit(other),
        }
        Outcome::Stay
    }

    fn edit(&mut self, key: Key) {
        let Some((_, field)) = self.focused() else {
            return;
        };
        let moves_on = match field {
            Field::Choice { options, selected } => step_choice(options, selected, key),
            Field::Picks { options, picked, cursor } => step_picks(options, picked, cursor, key),
            Field::Cycle { options, selected, .. } => {
                let count = options.len().max(1);
                match key {
                    Key::Right | Key::Character(' ') => *selected = (*selected + 1) % count,
                    Key::Left => *selected = (*selected + count - 1) % count,
                    _ => {}
                }
                matches!(key, Key::Up | Key::Down)
            }
            Field::Text { value, width, .. } => {
                edit_text(value, *width, key);
                matches!(key, Key::Up | Key::Down)
            }
            Field::Check { is_checked, is_locked, .. } => {
                if key == Key::Character(' ') && !*is_locked {
                    *is_checked = !*is_checked;
                }
                matches!(key, Key::Up | Key::Down)
            }
            Field::Button { .. } => matches!(key, Key::Up | Key::Down | Key::Left | Key::Right),
        };
        if moves_on {
            self.move_focus(matches!(key, Key::Down | Key::Right));
        }
    }

    #[must_use]
    pub fn text(&self, wanted: &str) -> String {
        self.elements
            .iter()
            .find_map(|element| match element {
                Element::Field { id, field: Field::Text { value, .. } } if *id == wanted => {
                    Some(value.trim().to_owned())
                }
                _ => None,
            })
            .unwrap_or_default()
    }

    #[must_use]
    pub fn choice(&self, wanted: &str) -> usize {
        self.elements
            .iter()
            .find_map(|element| match element {
                Element::Field { id, field: Field::Choice { selected, .. } } if *id == wanted => {
                    Some(*selected)
                }
                _ => None,
            })
            .unwrap_or_default()
    }

    #[must_use]
    pub fn picked(&self, wanted: &str) -> Vec<usize> {
        self.elements
            .iter()
            .find_map(|element| match element {
                Element::Field { id, field: Field::Picks { picked, .. } } if *id == wanted => Some(
                    picked
                        .iter()
                        .enumerate()
                        .filter(|(_, is_picked)| **is_picked)
                        .map(|(index, _)| index)
                        .collect(),
                ),
                _ => None,
            })
            .unwrap_or_default()
    }

    #[must_use]
    pub fn cycled(&self, wanted: &str) -> usize {
        self.elements
            .iter()
            .find_map(|element| match element {
                Element::Field { id, field: Field::Cycle { selected, .. } } if *id == wanted => {
                    Some(*selected)
                }
                _ => None,
            })
            .unwrap_or_default()
    }

    #[must_use]
    pub fn checked(&self, wanted: &str) -> bool {
        self.elements.iter().any(|element| {
            matches!(element, Element::Field { id, field: Field::Check { is_checked: true, .. } } if *id == wanted)
        })
    }

    #[must_use]
    pub fn lines(&self) -> Vec<Line> {
        let mut lines = Vec::new();
        for (index, element) in self.elements.iter().enumerate() {
            let is_focused = index == self.focus;
            match element {
                Element::Line(line) => lines.push(line.clone()),
                Element::Field { field, .. } => lines.extend(field_lines(field, is_focused)),
            }
        }
        lines
    }
}

fn step_choice(options: &[ChoiceOption], selected: &mut usize, key: Key) -> bool {
    let step: isize = match key {
        Key::Up => -1,
        Key::Down => 1,
        Key::Character(' ') => 0,
        _ => return false,
    };
    let mut candidate = isize::try_from(*selected).unwrap_or_default();
    loop {
        candidate += step;
        if candidate < 0 || candidate >= isize::try_from(options.len()).unwrap_or_default() {
            return step != 0;
        }
        let index = usize::try_from(candidate).unwrap_or_default();
        if options[index].is_enabled {
            *selected = index;
            return false;
        }
        if step == 0 {
            return false;
        }
    }
}

fn step_picks(options: &[ChoiceOption], picked: &mut [bool], cursor: &mut usize, key: Key) -> bool {
    match key {
        Key::Up if *cursor > 0 => *cursor -= 1,
        Key::Down if *cursor + 1 < options.len() => *cursor += 1,
        Key::Up | Key::Down => return true,
        Key::Character(' ') => {
            if let (Some(option), Some(is_picked)) = (options.get(*cursor), picked.get_mut(*cursor))
                && option.is_enabled
            {
                *is_picked = !*is_picked;
            }
        }
        _ => {}
    }
    false
}

fn edit_text(value: &mut String, width: usize, key: Key) {
    match key {
        Key::Character(character) if value.chars().count() < width => value.push(character),
        Key::Backspace => {
            value.pop();
        }
        _ => {}
    }
}

fn field_lines(field: &Field, is_focused: bool) -> Vec<Line> {
    match field {
        Field::Choice { options, selected } => options
            .iter()
            .enumerate()
            .map(|(index, option)| {
                let mark = if index == *selected { "(•)" } else { "( )" };
                let text = format!("  {mark} {}", option.text);
                let style = match (option.is_enabled, is_focused && index == *selected) {
                    (false, _) => Style::Dim,
                    (true, true) => Style::Selected,
                    (true, false) => Style::Normal,
                };
                Line::styled(text, style)
            })
            .collect(),
        Field::Picks { options, picked, cursor } => options
            .iter()
            .enumerate()
            .map(|(index, option)| {
                let mark = if picked.get(index).copied().unwrap_or(false) { "[x]" } else { "[ ]" };
                let style = match (option.is_enabled, is_focused && index == *cursor) {
                    (false, _) => Style::Dim,
                    (true, true) => Style::Selected,
                    (true, false) => Style::Normal,
                };
                Line::styled(format!("  {mark} {}", option.text), style)
            })
            .collect(),
        Field::Cycle { label, options, selected } => {
            let value = options.get(*selected).cloned().unwrap_or_default();
            let style = if is_focused { Style::Selected } else { Style::Normal };
            vec![Line::plain(format!("  {label:<LABEL_WIDTH$} ")).then(format!("< {value} >"), style)]
        }
        Field::Text { label, value, width, hint } => {
            let shown = format!("{value:<width$}");
            let mut line = Line::plain(format!("  {label:<LABEL_WIDTH$} ["));
            line = if is_focused {
                line.then(value.clone(), Style::Bold)
                    .then(" ", Style::Selected)
                    .then(" ".repeat(width.saturating_sub(value.chars().count() + 1)), Style::Normal)
            } else {
                line.then(shown, Style::Normal)
            };
            line = line.then("]", Style::Normal);
            if !hint.is_empty() {
                line = line.then(format!("  {hint}"), Style::Dim);
            }
            vec![line]
        }
        Field::Check { label, hint, is_checked, is_locked } => {
            let mark = if *is_checked { "[x]" } else { "[ ]" };
            let style = if is_focused { Style::Selected } else { Style::Normal };
            let mut line = Line::plain("  ").then(format!("{mark} {label}"), style);
            if !hint.is_empty() {
                line = line.then(format!("  {hint}"), Style::Dim);
            }
            if *is_locked {
                line = line.then("  (required)", Style::Dim);
            }
            vec![line]
        }
        Field::Button { label } => {
            let style = if is_focused { Style::Selected } else { Style::Normal };
            vec![Line::plain("").then(format!("[ {label} ]"), style)]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form() -> Form {
        Form::new(vec![
            Element::Line(Line::plain("Choose")),
            Element::Field {
                id: "disk",
                field: Field::Choice {
                    options: vec![
                        ChoiceOption { text: String::from("nvme0n1"), is_enabled: true },
                        ChoiceOption { text: String::from("sda stick"), is_enabled: false },
                        ChoiceOption { text: String::from("nvme1n1"), is_enabled: true },
                    ],
                    selected: 0,
                },
            },
            Element::Field {
                id: "name",
                field: Field::Text {
                    label: String::from("Name"),
                    value: String::new(),
                    width: 8,
                    hint: String::new(),
                },
            },
            Element::Field { id: "install", field: Field::Button { label: String::from("Install") } },
        ])
    }

    #[test]
    fn picks_toggle_with_space_and_cycles_wrap_both_ways() {
        let option = |text: &str| ChoiceOption { text: text.to_owned(), is_enabled: true };
        let mut form = Form::new(vec![
            Element::Field {
                id: "interfaces",
                field: Field::Picks {
                    options: vec![option("eno1"), option("eno2")],
                    picked: vec![true, false],
                    cursor: 0,
                },
            },
            Element::Field {
                id: "mode",
                field: Field::Cycle {
                    label: String::from("Bond mode"),
                    options: vec![String::from("active-backup"), String::from("802.3ad")],
                    selected: 0,
                },
            },
        ]);
        form.handle(Key::Down);
        form.handle(Key::Character(' '));
        assert_eq!(form.picked("interfaces"), vec![0, 1]);
        form.handle(Key::Down);
        form.handle(Key::Left);
        assert_eq!(form.cycled("mode"), 1);
        form.handle(Key::Right);
        assert_eq!(form.cycled("mode"), 0);
    }

    #[test]
    fn choices_skip_disabled_options_and_focus_moves_on_past_the_last() {
        let mut form = form();
        assert_eq!(form.handle(Key::Down), Outcome::Stay);
        assert_eq!(form.choice("disk"), 2);
        form.handle(Key::Down);
        for character in "node-123456".chars() {
            form.handle(Key::Character(character));
        }
        form.handle(Key::Backspace);
        assert_eq!(form.text("name"), "node-12");
        assert_eq!(form.handle(Key::Enter), Outcome::Submit);
        form.handle(Key::Tab);
        assert_eq!(form.handle(Key::Enter), Outcome::Pressed("install"));
        assert_eq!(form.handle(Key::Escape), Outcome::Back);
    }
}
