#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Character(char),
    Enter,
    Tab,
    BackTab,
    Backspace,
    Escape,
    Up,
    Down,
    Left,
    Right,
    Function(u8),
}

#[derive(Debug, Default)]
pub struct KeyDecoder {
    pending: Vec<u8>,
}

const ESCAPE: u8 = 0x1b;

fn escape_sequence(bytes: &[u8]) -> Option<(Key, usize)> {
    let known: [(&[u8], Key); 12] = [
        (b"\x1b[A", Key::Up),
        (b"\x1b[B", Key::Down),
        (b"\x1b[C", Key::Right),
        (b"\x1b[D", Key::Left),
        (b"\x1b[Z", Key::BackTab),
        (b"\x1bOA", Key::Up),
        (b"\x1bOB", Key::Down),
        (b"\x1bOC", Key::Right),
        (b"\x1bOD", Key::Left),
        (b"\x1bOR", Key::Function(3)),
        (b"\x1b[13~", Key::Function(3)),
        (b"\x1b[21~", Key::Function(10)),
    ];
    known
        .iter()
        .find(|(sequence, _)| bytes.starts_with(sequence))
        .map(|(sequence, key)| (*key, sequence.len()))
}

fn is_incomplete_escape(bytes: &[u8]) -> bool {
    bytes.len() < 5 && bytes.iter().skip(1).all(|byte| matches!(byte, b'[' | b'O' | b'0'..=b'9'))
}

impl KeyDecoder {
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<Key> {
        self.pending.extend_from_slice(bytes);
        let mut keys = Vec::new();
        while let Some(&first) = self.pending.first() {
            if first == ESCAPE {
                if let Some((key, used)) = escape_sequence(&self.pending) {
                    keys.push(key);
                    self.pending.drain(..used);
                    continue;
                }
                if self.pending.len() > 1 && is_incomplete_escape(&self.pending) {
                    break;
                }
                if self.pending.len() == 1 {
                    break;
                }
                keys.push(Key::Escape);
                self.pending.drain(..1);
                continue;
            }
            let key = match first {
                b'\r' | b'\n' => Key::Enter,
                b'\t' => Key::Tab,
                0x7f | 0x08 => Key::Backspace,
                printable if (0x20..0x7f).contains(&printable) => Key::Character(char::from(printable)),
                _ => {
                    self.pending.drain(..1);
                    continue;
                }
            };
            keys.push(key);
            self.pending.drain(..1);
        }
        keys
    }

    pub fn flush(&mut self) -> Vec<Key> {
        if self.pending == [ESCAPE] {
            self.pending.clear();
            return vec![Key::Escape];
        }
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serial_bytes_become_keys_even_when_a_sequence_arrives_in_pieces() {
        let mut decoder = KeyDecoder::default();
        assert_eq!(
            decoder.feed(b"ab\r\t"),
            vec![Key::Character('a'), Key::Character('b'), Key::Enter, Key::Tab]
        );
        assert_eq!(decoder.feed(b"\x1b["), Vec::new());
        assert_eq!(decoder.feed(b"B\x7f"), vec![Key::Down, Key::Backspace]);
        assert_eq!(decoder.feed(b"\x1b"), Vec::new());
        assert_eq!(decoder.flush(), vec![Key::Escape]);
        assert_eq!(decoder.feed(b"\x1b[Z\x1bOR"), vec![Key::BackTab, Key::Function(3)]);
    }
}
