//! Streaming checks on decoded content. Transport chunk boundaries are arbitrary.
//! A short alphabet alone is normal inside a long file or a JSON string.
use std::collections::VecDeque;

use crate::RepetitionPolicy;

#[derive(Default)]
pub(super) struct Watch {
    recent: VecDeque<char>,
    until_check: usize,
    fill: usize,
    json: Object,
}

impl Watch {
    pub fn repeated(&mut self, delta: &str, arguments: bool, policy: &RepetitionPolicy) -> bool {
        for c in delta.chars() {
            self.json.push(c);
            if self.recent.len() == policy.window {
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
            if self.fill >= policy.fill
                || (self.json.trailing >= policy.tail && self.fill >= policy.tail)
            {
                return true;
            }
            self.until_check += 1;
            if self.until_check < policy.stride {
                continue;
            }
            self.until_check = 0;
            let chars = self.recent.make_contiguous();
            if self.json.trailing >= policy.tail
                && small_alphabet(&chars[chars.len() - policy.tail..], policy.symbols)
            {
                return true;
            }
            // Native arguments may contain large repeated regions of legitimate code.
            let mut first = 1;
            let mut size = policy.text;
            loop {
                if arguments && self.json.trailing < size {
                    size = size.max(policy.arguments);
                }
                if size > chars.len() {
                    break;
                }
                let suffix = &chars[chars.len() - size..];
                if period(suffix, first, policy.copies).is_some() {
                    return true;
                }
                if size >= policy.window {
                    break;
                }
                // A period of a longer suffix must also fit its shorter tail.
                first = size / policy.copies + 1;
                let bound = if arguments && size < policy.arguments {
                    policy.arguments
                } else {
                    policy.window
                };
                size = (size * 2).min(bound);
            }
        }
        false
    }
}

/// Recovery requires the *entire* suffix to be filler or a single repeating
/// sequence. Seeing a loop somewhere after invalid arguments is insufficient.
pub(super) fn runaway_tail(tail: &str, policy: &RepetitionPolicy) -> bool {
    if tail.contains(['{', '[']) {
        return false;
    }
    if tail.chars().all(|c| c.is_whitespace() || c == '.') {
        return tail.chars().count() >= policy.tail;
    }
    let tail = tail.trim_start();
    let sample: Vec<_> = tail.chars().take(policy.window).collect();
    if sample.len() < policy.tail {
        return false;
    }
    let Some(period) = period(&sample, 1, policy.copies) else {
        return false;
    };
    tail.chars()
        .zip(sample[..period].iter().cycle())
        .all(|(a, &b)| a == b)
}

// A non-uniform pattern must repeat its first transition. Reject candidates
// without that transition before comparing a potentially long shared prefix.
fn period(chars: &[char], first: usize, copies: usize) -> Option<usize> {
    let last = chars.len() / copies;
    if first > last {
        return None;
    }
    let Some(edge) = chars[..=last].iter().position(|&c| c != chars[0]) else {
        return chars[last..]
            .iter()
            .all(|&c| c == chars[0])
            .then_some(first);
    };
    (first.max(edge + 1)..=last).find(|&p| {
        chars[p + edge - 1] == chars[0]
            && chars[p + edge] == chars[edge]
            && chars[p..] == chars[..chars.len() - p]
    })
}

fn small_alphabet(chars: &[char], limit: usize) -> bool {
    let mut alphabet = Vec::with_capacity(limit);
    for &c in chars {
        if !alphabet.contains(&c) {
            if alphabet.len() == limit {
                return false;
            }
            alphabet.push(c);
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
    fn periods_match_direct_comparison_with_and_without_a_shorter_window() {
        for len in 0..=12 {
            for bits in 0..(1 << len) {
                let chars: Vec<_> = (0..len)
                    .map(|i| if bits & (1 << i) == 0 { 'β' } else { '中' })
                    .collect();
                for copies in [2, 3, 4, 8] {
                    for first in 1..=len / copies + 1 {
                        let expected =
                            (first..=len / copies).find(|&p| chars[p..] == chars[..len - p]);
                        assert_eq!(period(&chars, first, copies), expected);
                    }
                }
            }
        }
    }

    #[test]
    fn repeated_suffixes_are_detected_across_delta_boundaries() {
        let policy = RepetitionPolicy::default();
        for text in [
            format!("{{\"step\":\"run\"}}{}", " \n.\n".repeat(80)),
            format!("{{\"step\":\"run\"}}{}", "1s\n".repeat(120)),
            "sentence emitted again. ".repeat(70),
            "回复不断重复。".repeat(200),
            " ".repeat(1200),
        ] {
            let mut watch = Watch::default();
            assert!(text
                .chars()
                .any(|c| watch.repeated(&c.to_string(), false, &policy)));
        }
    }

    #[test]
    fn custom_windows_distinguish_text_arguments_and_complete_json() {
        let policy = RepetitionPolicy {
            text: 130,
            arguments: 2_100,
            stride: 10,
            copies: 4,
            fill: 200,
            tail: 64,
            symbols: 2,
            window: 9_000,
        };
        let mut watch = Watch::default();
        assert!(!watch.repeated(&"ab".repeat(64), false, &policy));
        assert!(watch.repeated("ab", false, &policy));
        let mut watch = Watch::default();
        assert!(!watch.repeated(&"abc".repeat(699), true, &policy));
        assert!(watch.repeated("abc", true, &policy));
        assert!(Watch::default().repeated(&".".repeat(200), true, &policy));
        assert!(!Watch::default().repeated(&".".repeat(199), true, &policy));
        let mut watch = Watch::default();
        assert!(!watch.repeated("{}", true, &policy));
        assert!(watch.repeated(&"ab".repeat(34), true, &policy));
        assert!(runaway_tail(&"ab".repeat(32), &policy));
        assert!(!runaway_tail(&format!("{}x", "ab".repeat(32)), &policy));
        assert!(!runaway_tail(&format!("{}[]", "ab".repeat(32)), &policy));
        let mut watch = Watch::default();
        for i in 0..2_000 {
            assert!(!watch.repeated(&format!("value{i}\n"), true, &policy));
        }
        assert_eq!(watch.recent.len(), policy.window);
    }

    #[test]
    fn only_a_wholly_repeating_tail_can_be_trimmed() {
        let policy = RepetitionPolicy::default();
        assert!(runaway_tail(&"  .\n".repeat(100), &policy));
        assert!(runaway_tail(&"1s\n".repeat(100), &policy));
        assert!(runaway_tail(&"重复内容。".repeat(200), &policy));
        assert!(!runaway_tail(
            &format!("not a loop{}", ".".repeat(1000)),
            &policy
        ));
        assert!(!runaway_tail(
            &format!("{}extra", ".".repeat(1000)),
            &policy
        ));
        assert!(!runaway_tail(&"{}".repeat(300), &policy));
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
        let policy = RepetitionPolicy::default();
        assert!(!watch.repeated(&args, true, &policy));
        assert_eq!(watch.recent.len(), policy.window);
        assert!(watch.repeated(&".".repeat(policy.tail), true, &policy));
    }
}
