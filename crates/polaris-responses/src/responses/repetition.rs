//! Streaming checks on decoded content. Transport chunk boundaries are arbitrary.
//! A short alphabet alone is normal inside a long file or a JSON string.
use std::collections::VecDeque;

const WINDOW: usize = 8192;
const STRIDE: usize = 64;

#[derive(Default)]
pub(super) struct Watch {
    recent: VecDeque<char>,
    until_check: usize,
    fill: usize,
    json: Object,
}

impl Watch {
    pub fn repeated(&mut self, delta: &str, arguments: bool) -> bool {
        for c in delta.chars() {
            self.json.push(c);
            if self.recent.len() == WINDOW {
                self.recent.pop_front();
            }
            self.recent.push_back(c);
            self.fill = if c.is_whitespace() || c == '.' {
                self.fill + 1
            } else {
                0
            };
            // Once a complete action is available, a runaway tail can be
            // discarded without ever counting its contents as code.
            if self.fill >= 1024 || (self.json.trailing >= 256 && self.fill >= 256) {
                return true;
            }
            self.until_check += 1;
            if self.until_check < STRIDE {
                continue;
            }
            self.until_check = 0;
            let chars = self.recent.make_contiguous();
            if self.json.trailing >= 256 && small_alphabet(&chars[chars.len() - 256..]) {
                return true;
            }
            // Allow larger repeated fragments in native arguments (file bodies
            // and shell scripts). Require at least eight verbatim copies.
            for size in [1024, 2048, 4096, WINDOW] {
                if size > chars.len() {
                    break;
                }
                if arguments && self.json.trailing < size && size < 4096 {
                    continue;
                }
                let suffix = &chars[chars.len() - size..];
                if (1..=size / 8).any(|p| suffix[p..] == suffix[..size - p]) {
                    return true;
                }
            }
        }
        false
    }
}

/// Recovery requires the *entire* suffix to be filler or a single repeating
/// sequence. Seeing a loop somewhere after invalid arguments is insufficient.
pub(super) fn runaway_tail(tail: &str) -> bool {
    if tail.contains(['{', '[']) {
        return false;
    }
    if tail.chars().all(|c| c.is_whitespace() || c == '.') {
        return tail.chars().count() >= 256;
    }
    let tail = tail.trim_start();
    let sample: Vec<_> = tail.chars().take(WINDOW).collect();
    if sample.len() < 256 {
        return false;
    }
    let Some(period) = (1..=sample.len() / 8).find(|&p| sample[p..] == sample[..sample.len() - p])
    else {
        return false;
    };
    tail.chars()
        .zip(sample[..period].iter().cycle())
        .all(|(a, &b)| a == b)
}

fn small_alphabet(chars: &[char]) -> bool {
    let mut alphabet = ['\0'; 8];
    let mut used = 0;
    for &c in chars {
        if !alphabet[..used].contains(&c) {
            if used == alphabet.len() {
                return false;
            }
            alphabet[used] = c;
            used += 1;
        }
    }
    true
}

/// Fast boundary hint only. Recovery always requires a real JSON parse.
#[derive(Default)]
enum ObjectState {
    #[default]
    Initial,
    Body,
    Closed,
    Plain,
}

#[derive(Default)]
struct Object {
    state: ObjectState,
    depth: usize,
    quoted: bool,
    escaped: bool,
    trailing: usize,
}

impl Object {
    fn push(&mut self, c: char) {
        match self.state {
            ObjectState::Initial if c.is_whitespace() => {}
            ObjectState::Initial if c == '{' => {
                self.state = ObjectState::Body;
                self.depth = 1;
            }
            ObjectState::Initial => self.state = ObjectState::Plain,
            ObjectState::Plain => {}
            ObjectState::Closed => self.trailing += 1,
            ObjectState::Body if self.escaped => self.escaped = false,
            ObjectState::Body if self.quoted && c == '\\' => self.escaped = true,
            ObjectState::Body if c == '"' => self.quoted = !self.quoted,
            ObjectState::Body if self.quoted => {}
            ObjectState::Body if c == '{' => self.depth += 1,
            ObjectState::Body if c == '}' => {
                self.depth -= 1;
                if self.depth == 0 {
                    self.state = ObjectState::Closed;
                }
            }
            ObjectState::Body => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_suffixes_are_detected_across_delta_boundaries() {
        for text in [
            format!("{{\"step\":\"run\"}}{}", " \n.\n".repeat(80)),
            format!("{{\"step\":\"run\"}}{}", "1s\n".repeat(120)),
            "sentence emitted again. ".repeat(70),
            "回复不断重复。".repeat(200),
            " ".repeat(1200),
        ] {
            let mut watch = Watch::default();
            assert!(text.chars().any(|c| watch.repeated(&c.to_string(), false)));
        }
    }

    #[test]
    fn only_a_wholly_repeating_tail_can_be_trimmed() {
        assert!(runaway_tail(&"  .\n".repeat(100)));
        assert!(runaway_tail(&"1s\n".repeat(100)));
        assert!(runaway_tail(&"重复内容。".repeat(200)));
        assert!(!runaway_tail(&format!("not a loop{}", ".".repeat(1000))));
        assert!(!runaway_tail(&format!("{}extra", ".".repeat(1000))));
        assert!(!runaway_tail(&"{}".repeat(300)));
    }

    #[test]
    fn changing_code_and_quoted_braces_are_not_trailing_loops() {
        let mut watch = Watch::default();
        let mut code = String::from("let closing = \"}\";");
        code.push_str(&".".repeat(300));
        for i in 0..1800 {
            code.push_str(&format!("\nconst N{i}: u32 = {i};"));
        }
        let args = serde_json::json!({"contents": code, "key":{"nested":true}}).to_string();
        assert!(!watch.repeated(&args, true));
        assert_eq!(watch.recent.len(), WINDOW);
        assert!(watch.repeated(&".".repeat(256), true));
    }
}
