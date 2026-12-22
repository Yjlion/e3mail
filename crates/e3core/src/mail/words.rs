// SPDX-License-Identifier: MPL-2.0
use super::calendar::Event;
use super::ical::PartStat;
use super::types::Detail;

/// What a mail about an event says of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Invite<'a> {
    New,
    Changed,
    Cancelled,
    /// `who` answers, in a mail to the organizer.
    Answer {
        who: &'a str,
        status: PartStat,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InviteText {
    pub subject: String,
    /// One sentence: who does what.
    pub opening: String,
    /// "When: …", "Where: …", one each. Not used in an answer.
    pub facts: Vec<String>,
}

/// The text e3mail itself puts into mail, in the writer's language and with
/// their dates. The app supplies it: the engine translates nothing (ADR 0030).
pub trait Words {
    /// The line above a quoted message: "On … wrote:".
    fn attribution(&self, m: &Detail) -> String;
    /// The lines above a forwarded message: that it is one, from whom, when,
    /// about what and to whom.
    fn forwarded(&self, m: &Detail) -> String;
    fn invite(&self, kind: Invite<'_>, e: &Event) -> InviteText;
}
