//! GTK3 IME -> Servo 0.9.0 `ImeEvent` mapping (Telex / vietnamesekey).
//!
//! Servo 0.9.0 `ImeEvent` has exactly four variants (doc.servo.org,
//! checked 22/12/2026):
//!
//! ```text
//! pub enum ImeEvent {
//!     Update(String, Option<(usize, usize)>), // UTF-8 byte offsets
//!     Commit(String),                          // may arrive with no preedit
//!     DeleteSurrounding { before: usize, after: usize }, // UTF-8 bytes
//!     Dismissed,
//! }
//! ```
//!
//! There is no separate "composition end" variant in 0.9.0, and a real
//! embedder (Skiff, Servo 0.9) reports Servo *ignores* the text of a
//! composition-end event and keeps the preedit as-is. Consequence for
//! Telex: every final string must go through `Commit`, and a commit
//! that differs from the current preedit must not be preceded by an
//! `Update("")` that would delete-then-insert in the wrong order.
//!
//! GTK side (`GtkIMMulticontext` via Fcitx5) emits: `commit`,
//! `preedit-start`, `preedit-changed`, `preedit-end`,
//! `delete-surrounding` (offset/length in *characters*, relative to
//! cursor), `retrieve-surrounding`. The embedder must answer
//! retrieve-surrounding from the text Servo reported in
//! `InputMethodControl` (text + insertion_point), otherwise Telex
//! backspace-rewrite of an already-committed syllable cannot work.

/// One GTK IMContext signal, already translated out of GDK types.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GtkImeSignal {
    /// `preedit-changed`: current preedit string + cursor byte offset.
    PreeditChanged { text: String, cursor_bytes: usize },
    /// `preedit-end`.
    PreeditEnd,
    /// `commit`: final text from the input method.
    Commit(String),
    /// `delete-surrounding`: GTK counts in characters, offset may be
    /// negative (before cursor). Converted to Servo byte counts by
    /// [`ImeBridge::on_gtk_signal`] using the surrounding text.
    DeleteSurrounding { offset_chars: i32, n_chars: i32 },
    /// Focus left the Servo viewport (omnibox, other tab, window blur).
    FocusOut,
    /// Servo hid the embedder control (`hide_embedder_control`).
    ServoHidControl,
}

/// One action the embedder must perform, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServoImeAction {
    /// `InputEvent::Ime(ImeEvent::Update(text, Some((cursor, cursor))))`
    Update { text: String, cursor_bytes: usize },
    /// `InputEvent::Ime(ImeEvent::Commit(text))`
    Commit(String),
    /// `InputEvent::Ime(ImeEvent::DeleteSurrounding { before, after })`
    /// — counts are UTF-8 bytes.
    DeleteSurrounding { before: usize, after: usize },
    /// `InputEvent::Ime(ImeEvent::Dismissed)`
    Dismissed,
    /// Call `gtk_im_context_reset()`; do not forward anything to Servo.
    ResetGtkContext,
    /// Nothing to forward (duplicate / no-op guard).
    None,
}

/// Stateful bridge for one Servo viewport.
///
/// Invariants enforced here (each is a real Telex failure mode):
/// - commit == current preedit text: send `Commit` only, never
///   `Update("")` + `Commit` (would flicker and can double-delete).
/// - commit != preedit: send `Commit` only; Servo replaces the
///   composition with the committed text.
/// - empty commit with no preedit: drop (Fcitx5 emits these on focus
///   changes; forwarding inserts nothing but resets composition).
/// - focus-out with a live preedit: commit the preedit first if it is
///   non-empty (Chrome behaviour), then reset GTK. Losing the syllable
///   the user already typed is the worst outcome.
/// - delete-surrounding byte counts are computed on UTF-8 boundaries
///   of the surrounding text Servo reported; a request that would
///   split a multi-byte Vietnamese character is clamped to the
///   character boundary, never forwarded raw.
#[derive(Debug, Default)]
pub struct ImeBridge {
    preedit: String,
    /// Surrounding text + cursor byte offset, from the last
    /// `InputMethodControl` Servo sent (show_embedder_control).
    surrounding: String,
    cursor_bytes: usize,
    control_visible: bool,
}

impl ImeBridge {
    pub fn new() -> Self {
        Self::default()
    }

    /// Servo showed the IME embedder control for a focused editable.
    pub fn on_servo_show_control(&mut self, text: &str, insertion_point_chars: Option<u32>) {
        self.control_visible = true;
        self.surrounding = text.to_string();
        self.cursor_bytes = match insertion_point_chars {
            Some(chars) => byte_offset_of_char(text, chars as usize),
            None => text.len(),
        };
        self.preedit.clear();
    }

    pub fn preedit(&self) -> &str {
        &self.preedit
    }

    pub fn on_gtk_signal(&mut self, signal: GtkImeSignal) -> Vec<ServoImeAction> {
        match signal {
            GtkImeSignal::PreeditChanged { text, cursor_bytes } => {
                if !self.control_visible {
                    return vec![ServoImeAction::None];
                }
                let cursor = clamp_to_boundary(&text, cursor_bytes);
                if text == self.preedit {
                    return vec![ServoImeAction::None];
                }
                self.preedit = text.clone();
                vec![ServoImeAction::Update {
                    text,
                    cursor_bytes: cursor,
                }]
            }
            GtkImeSignal::PreeditEnd => {
                // GTK fires preedit-end around commit; the commit signal
                // itself carries the final text. Forwarding anything
                // here is how syllables get duplicated.
                vec![ServoImeAction::None]
            }
            GtkImeSignal::Commit(text) => {
                if text.is_empty() && self.preedit.is_empty() {
                    return vec![ServoImeAction::None];
                }
                self.preedit.clear();
                vec![ServoImeAction::Commit(text)]
            }
            GtkImeSignal::DeleteSurrounding {
                offset_chars,
                n_chars,
            } => {
                if n_chars <= 0 {
                    return vec![ServoImeAction::None];
                }
                let (before, after) = self.delete_surrounding_bytes(offset_chars, n_chars);
                if before == 0 && after == 0 {
                    return vec![ServoImeAction::None];
                }
                vec![ServoImeAction::DeleteSurrounding { before, after }]
            }
            GtkImeSignal::FocusOut => {
                let mut actions = Vec::new();
                if !self.preedit.is_empty() {
                    actions.push(ServoImeAction::Commit(std::mem::take(&mut self.preedit)));
                }
                actions.push(ServoImeAction::ResetGtkContext);
                actions
            }
            GtkImeSignal::ServoHidControl => {
                self.control_visible = false;
                if self.preedit.is_empty() {
                    vec![ServoImeAction::ResetGtkContext]
                } else {
                    // Servo took focus away mid-composition: the preedit
                    // belongs to a field that no longer has focus, so it
                    // must be dismissed, not committed into the void.
                    self.preedit.clear();
                    vec![
                        ServoImeAction::Dismissed,
                        ServoImeAction::ResetGtkContext,
                    ]
                }
            }
        }
    }

    /// GTK (offset_chars, n_chars) -> Servo (before_bytes, after_bytes),
    /// clamped to the surrounding text and to UTF-8 boundaries.
    fn delete_surrounding_bytes(&self, offset_chars: i32, n_chars: i32) -> (usize, usize) {
        let text = &self.surrounding;
        let cursor_char = text[..clamp_to_boundary(text, self.cursor_bytes)]
            .chars()
            .count() as i64;
        let start_char = (cursor_char + offset_chars as i64).max(0);
        let end_char = (start_char + n_chars as i64).min(text.chars().count() as i64);
        if end_char <= start_char {
            return (0, 0);
        }
        let start_byte = byte_offset_of_char(text, start_char as usize);
        let end_byte = byte_offset_of_char(text, end_char as usize);
        let cursor = clamp_to_boundary(text, self.cursor_bytes);
        let before = cursor.saturating_sub(start_byte.min(cursor));
        let after = end_byte.saturating_sub(cursor.max(start_byte));
        (before, after)
    }
}

fn byte_offset_of_char(text: &str, char_index: usize) -> usize {
    match text.char_indices().nth(char_index) {
        Some((byte, _)) => byte,
        None => text.len(),
    }
}

fn clamp_to_boundary(text: &str, byte_offset: usize) -> usize {
    let mut offset = byte_offset.min(text.len());
    while offset > 0 && !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bridge_with_control() -> ImeBridge {
        let mut b = ImeBridge::new();
        b.on_servo_show_control("", Some(0));
        b
    }

    #[test]
    fn telex_preedit_then_commit_same_text_sends_commit_only() {
        // vietnamesekey Telex: "tieengs" composes "tiếng" as preedit,
        // then commits it. No Update("") may precede the commit.
        let mut b = bridge_with_control();
        let a = b.on_gtk_signal(GtkImeSignal::PreeditChanged {
            text: "tiế".into(),
            cursor_bytes: 5,
        });
        assert_eq!(
            a,
            vec![ServoImeAction::Update {
                text: "tiế".into(),
                cursor_bytes: 5
            }]
        );
        let a = b.on_gtk_signal(GtkImeSignal::PreeditChanged {
            text: "tiếng".into(),
            cursor_bytes: 7,
        });
        assert!(matches!(a[0], ServoImeAction::Update { .. }));
        let a = b.on_gtk_signal(GtkImeSignal::Commit("tiếng".into()));
        assert_eq!(a, vec![ServoImeAction::Commit("tiếng".into())]);
        assert_eq!(b.preedit(), "");
    }

    #[test]
    fn commit_without_preedit_is_plain_insertion() {
        // Email/password fields: Fcitx5 may commit with no preedit.
        // Servo 0.9 Commit explicitly supports this.
        let mut b = bridge_with_control();
        let a = b.on_gtk_signal(GtkImeSignal::Commit("a".into()));
        assert_eq!(a, vec![ServoImeAction::Commit("a".into())]);
    }

    #[test]
    fn empty_commit_and_duplicate_preedit_are_dropped() {
        let mut b = bridge_with_control();
        assert_eq!(
            b.on_gtk_signal(GtkImeSignal::Commit(String::new())),
            vec![ServoImeAction::None]
        );
        let sig = GtkImeSignal::PreeditChanged {
            text: "â".into(),
            cursor_bytes: 2,
        };
        assert!(matches!(
            b.on_gtk_signal(sig.clone())[0],
            ServoImeAction::Update { .. }
        ));
        assert_eq!(b.on_gtk_signal(sig), vec![ServoImeAction::None]);
    }

    #[test]
    fn focus_out_commits_live_preedit_then_resets() {
        let mut b = bridge_with_control();
        b.on_gtk_signal(GtkImeSignal::PreeditChanged {
            text: "được".into(),
            cursor_bytes: 7,
        });
        let a = b.on_gtk_signal(GtkImeSignal::FocusOut);
        assert_eq!(
            a,
            vec![
                ServoImeAction::Commit("được".into()),
                ServoImeAction::ResetGtkContext
            ]
        );
    }

    #[test]
    fn servo_hiding_control_dismisses_instead_of_committing() {
        let mut b = bridge_with_control();
        b.on_gtk_signal(GtkImeSignal::PreeditChanged {
            text: "ư".into(),
            cursor_bytes: 2,
        });
        let a = b.on_gtk_signal(GtkImeSignal::ServoHidControl);
        assert_eq!(
            a,
            vec![
                ServoImeAction::Dismissed,
                ServoImeAction::ResetGtkContext
            ]
        );
        // After hide, stray preedit signals must not reach Servo.
        assert_eq!(
            b.on_gtk_signal(GtkImeSignal::PreeditChanged {
                text: "x".into(),
                cursor_bytes: 1
            }),
            vec![ServoImeAction::None]
        );
    }

    #[test]
    fn delete_surrounding_counts_utf8_bytes_not_chars() {
        // Surrounding "tiếng Việt", cursor after "tiếng " (6 chars).
        // GTK asks to delete 2 chars before cursor: "g " = 2 bytes.
        // Deleting "ế" (1 char) must report 3 bytes, not 1.
        let mut b = ImeBridge::new();
        b.on_servo_show_control("tiếng Việt", Some(6));
        let a = b.on_gtk_signal(GtkImeSignal::DeleteSurrounding {
            offset_chars: -2,
            n_chars: 2,
        });
        assert_eq!(
            a,
            vec![ServoImeAction::DeleteSurrounding {
                before: 2,
                after: 0
            }]
        );

        let mut b = ImeBridge::new();
        b.on_servo_show_control("tiếng", Some(3)); // cursor after "tiế"
        let a = b.on_gtk_signal(GtkImeSignal::DeleteSurrounding {
            offset_chars: -1,
            n_chars: 1,
        });
        assert_eq!(
            a,
            vec![ServoImeAction::DeleteSurrounding {
                before: 3, // 'ế' is 3 UTF-8 bytes
                after: 0
            }]
        );
    }

    #[test]
    fn delete_surrounding_clamps_to_text() {
        let mut b = ImeBridge::new();
        b.on_servo_show_control("ab", Some(2));
        let a = b.on_gtk_signal(GtkImeSignal::DeleteSurrounding {
            offset_chars: -10,
            n_chars: 20,
        });
        assert_eq!(
            a,
            vec![ServoImeAction::DeleteSurrounding {
                before: 2,
                after: 0
            }]
        );
    }
}
