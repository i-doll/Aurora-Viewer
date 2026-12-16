// Original copyright notices of the code this file ports or follows, from the
// Firestorm sources (indra/):
//   [Firestorm] newview/rlvhandler.cpp
//     Copyright (c) 2009-2018, Kitty Barnett
//     originally LGPL 2.1
// Firestorm's changes to these sources: Copyright (C) The Phoenix Firestorm
// Project, Inc. Translated to Rust and modified by the Aurora Viewer
// contributors from October 2026 on (dates in the Git history). LGPL 2.1 code
// is distributed here under GPL-3.0-or-later.
// See NOTICE.md.

//! Drain one owned viewer item at a time. The caller keeps the batch
//! and handles other commands before advancing to the next item.
use super::{Command, Param, Rlva, Uuid};

impl Rlva {
    pub(crate) fn drain_version(&mut self, actor: Uuid, command: &Command) -> bool {
        let Param::Reply(channel) = command.param else { return false };
        let Some(kind) = super::dictionary::version_kind(&command.behaviour) else {
            return false;
        };
        let live = self.rewind(command);
        let text = self.version.answer(actor, kind, command);
        self.resume(live);
        if let Some(text) = text {
            self.publish_inline(channel, &command.behaviour, text);
            return true;
        }
        false
    }
}
