// Original copyright notices of the code this file ports or follows, from the
// Second Life viewer and Firestorm sources (indra/):
//   newview/rlvdefines.h, newview/rlvhelper.cpp
//     Copyright (c) 2009-2020, Kitty Barnett
//     originally LGPL 2.1
//   newview/rlvhandler.cpp
//     Copyright (c) 2009-2018, Kitty Barnett
//     originally LGPL 2.1
// Firestorm's changes to these sources: Copyright (C) The Phoenix Firestorm
// Project, Inc. Translated to Rust and modified by the Aurora Viewer
// contributors from October 2026 on (dates in the Git history). LGPL 2.1 code
// is distributed here under GPL-3.0-or-later.
// See NOTICE.md.

//! The Legacy Viewer's behaviour dictionary, in registration order: the list
//! @getcommand walks. Port of RlvBehaviourDictionary::RlvBehaviourDictionary
//! and getCommands (indra/newview/rlvhelper.cpp, originally LGPL 2.1).
//!
//! Only dictionary entries are listed: the @setdebug_/@getdebug_ and
//! @setenv_/@getenv_ names, @setrot and the local modifiers
//! (`setoverlay_alpha`, `setsphere_mode`…) are handled outside it and never
//! appear in a @getcommand reply.

/// RLV_TYPE_ADDREM, RLV_TYPE_FORCE and RLV_TYPE_REPLY (indra/newview/rlvdefines.h).
pub(super) const ADD: u8 = 0b0011;
pub(super) const FORCE: u8 = 0b0100;
pub(super) const REPLY: u8 = 0b1000;
/// RlvBehaviourInfo::BHVR_STRICT: also listed with "_sec".
const STRICT: u8 = 0b1_0000;
/// RlvBehaviourInfo::BHVR_EXPERIMENTAL: left out by addEntry when
/// RLVaExperimentalCommands is off.
const EXPERIMENTAL: u8 = 0b10_0000;

/// The entries of RlvBehaviourDictionary's constructor, one per addEntry, with
/// their parameter type and flags (a processor's type comes from its base:
/// RlvBehaviourProcessor and the toggles are ADDREM, RlvForceProcessor FORCE,
/// RlvReplyProcessor REPLY).
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(super) enum VersionKind {
    Life,
    Love,
    Numeric,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(super) enum Route {
    Legacy,
    Version(VersionKind),
}

#[derive(Copy, Clone)]
struct Row {
    name: &'static str,
    flags: u8,
    route: Route,
}

const fn legacy(name: &'static str, flags: u8) -> Row {
    Row {
        name,
        flags,
        route: Route::Legacy,
    }
}
const fn version(name: &'static str, kind: VersionKind) -> Row {
    Row {
        name,
        flags: REPLY,
        route: Route::Version(kind),
    }
}

pub(super) fn version_kind(name: &str) -> Option<VersionKind> {
    ENTRIES.iter().rev().find_map(|row| match row.route {
        Route::Version(kind) if row.name.eq_ignore_ascii_case(name) => Some(kind),
        _ => None,
    })
}

const ENTRIES: &[Row] = &[
    legacy("acceptpermission", ADD),
    legacy("accepttp", ADD | STRICT),
    legacy("accepttprequest", ADD | STRICT),
    legacy("addattach", ADD),
    legacy("addoutfit", ADD),
    legacy("allowidle", ADD | EXPERIMENTAL),
    legacy("alwaysrun", ADD),
    legacy("attachthis", ADD),
    legacy("attachallthis", ADD),
    legacy("attachthis_except", ADD),
    legacy("attachallthis_except", ADD),
    legacy("buy", ADD),
    legacy("chatwhisper", ADD),
    legacy("chatnormal", ADD),
    legacy("chatshout", ADD),
    legacy("detach", ADD),
    legacy("detachthis", ADD),
    legacy("detachallthis", ADD),
    legacy("detachthis_except", ADD),
    legacy("detachallthis_except", ADD),
    legacy("edit", ADD),
    legacy("editattach", ADD),
    legacy("editobj", ADD),
    legacy("editworld", ADD),
    legacy("viewtransparent", ADD | EXPERIMENTAL),
    legacy("viewwireframe", ADD | EXPERIMENTAL),
    legacy("emote", ADD),
    legacy("fartouch", ADD),
    legacy("fly", ADD),
    legacy("interact", ADD),
    legacy("jump", ADD),
    legacy("notify", ADD),
    legacy("pay", ADD),
    legacy("permissive", ADD),
    legacy("recvchat", ADD | STRICT),
    legacy("recvchatfrom", ADD | STRICT),
    legacy("recvemote", ADD | STRICT),
    legacy("recvemotefrom", ADD | STRICT),
    legacy("recvim", ADD | STRICT),
    legacy("recvimfrom", ADD | STRICT),
    legacy("redirchat", ADD),
    legacy("rediremote", ADD),
    legacy("remattach", ADD),
    legacy("remoutfit", ADD),
    legacy("rez", ADD),
    legacy("sendchannel", ADD | STRICT),
    legacy("sendchannel_except", ADD | STRICT | EXPERIMENTAL),
    legacy("sendchat", ADD),
    legacy("sendim", ADD | STRICT),
    legacy("sendimto", ADD | STRICT),
    legacy("sendgesture", ADD | EXPERIMENTAL),
    legacy("setdebug", ADD),
    legacy("setenv", ADD),
    legacy("setgroup", ADD),
    legacy("share", ADD | STRICT),
    legacy("sharedunwear", ADD),
    legacy("sharedwear", ADD),
    legacy("showhovertext", ADD),
    legacy("showhovertextall", ADD),
    legacy("showhovertexthud", ADD),
    legacy("showhovertextworld", ADD),
    legacy("showinv", ADD),
    legacy("showloc", ADD),
    legacy("showminimap", ADD),
    legacy("shownames", ADD | STRICT),
    legacy("shownametags", ADD | STRICT),
    legacy("shownearby", ADD | EXPERIMENTAL),
    legacy("showself", ADD | EXPERIMENTAL),
    legacy("showselfhead", ADD | EXPERIMENTAL),
    legacy("showworldmap", ADD),
    legacy("sit", ADD),
    legacy("sittp", ADD),
    legacy("standtp", ADD),
    legacy("startim", ADD | STRICT),
    legacy("startimto", ADD | STRICT),
    legacy("temprun", ADD),
    legacy("touchall", ADD),
    legacy("touchattach", ADD),
    legacy("touchattachother", ADD),
    legacy("touchattachself", ADD),
    legacy("touchfar", ADD),
    legacy("touchhud", ADD),
    legacy("touchme", ADD),
    legacy("touchthis", ADD),
    legacy("touchworld", ADD),
    legacy("tplm", ADD),
    legacy("tploc", ADD),
    legacy("tplocal", ADD | EXPERIMENTAL),
    legacy("tplure", ADD | STRICT),
    legacy("tprequest", ADD | STRICT),
    legacy("unsharedunwear", ADD),
    legacy("unsharedwear", ADD),
    legacy("unsit", ADD),
    legacy("viewnote", ADD),
    legacy("viewscript", ADD),
    legacy("viewtexture", ADD),
    legacy("setcam", ADD),
    legacy("setcam_avdist", ADD),
    legacy("setcam_avdistmin", ADD | EXPERIMENTAL),
    legacy("setcam_avdistmax", ADD | EXPERIMENTAL),
    legacy("setcam_origindistmin", ADD | EXPERIMENTAL),
    legacy("setcam_origindistmax", ADD | EXPERIMENTAL),
    legacy("setcam_eyeoffset", ADD),
    legacy("setcam_eyeoffsetscale", ADD),
    legacy("setcam_focusoffset", ADD),
    legacy("setcam_fovmin", ADD),
    legacy("setcam_fovmax", ADD),
    legacy("setcam_mouselook", ADD),
    legacy("setcam_textures", ADD),
    legacy("setcam_unlock", ADD),
    legacy("camavdist", ADD),
    legacy("camdistmin", ADD),
    legacy("camdistmax", ADD),
    legacy("camtextures", ADD),
    legacy("camzoommin", ADD),
    legacy("camzoommax", ADD),
    legacy("camunlock", ADD),
    legacy("setoverlay", ADD),
    legacy("setoverlay_touch", ADD),
    legacy("setoverlay_tween", FORCE),
    legacy("setsphere", ADD),
    legacy("attach", FORCE),
    legacy("attachall", FORCE),
    legacy("attachover", FORCE),
    legacy("attachallover", FORCE),
    legacy("attachthis", FORCE),
    legacy("attachallthis", FORCE),
    legacy("attachthisover", FORCE),
    legacy("attachallthisover", FORCE),
    legacy("detach", FORCE),
    legacy("detachall", FORCE),
    legacy("detachthis", FORCE),
    legacy("detachallthis", FORCE),
    legacy("remattach", FORCE),
    legacy("remoutfit", FORCE),
    legacy("addoutfit", FORCE),
    legacy("addoutfitall", FORCE),
    legacy("addoutfitover", FORCE),
    legacy("addoutfitallover", FORCE),
    legacy("addoutfitthis", FORCE),
    legacy("addoutfitallthis", FORCE),
    legacy("addoutfitthisover", FORCE),
    legacy("addoutfitallthisover", FORCE),
    legacy("attachoverorreplace", FORCE),
    legacy("attachalloverorreplace", FORCE),
    legacy("attachthisoverorreplace", FORCE),
    legacy("attachallthisoverorreplace", FORCE),
    legacy("adjustheight", FORCE),
    legacy("detachme", FORCE),
    legacy("fly", FORCE),
    legacy("setcam_focus", FORCE | EXPERIMENTAL),
    legacy("setcam_eyeoffset", FORCE),
    legacy("setcam_eyeoffsetscale", FORCE),
    legacy("setcam_focusoffset", FORCE),
    legacy("setcam_fov", FORCE | EXPERIMENTAL),
    legacy("setcam_mode", FORCE | EXPERIMENTAL),
    legacy("setgroup", FORCE),
    legacy("sit", FORCE),
    legacy("sitground", FORCE),
    legacy("tpto", FORCE),
    legacy("unsit", FORCE),
    legacy("findfolder", REPLY),
    legacy("findfolders", REPLY),
    legacy("getaddattachnames", REPLY | EXPERIMENTAL),
    legacy("getaddoutfitnames", REPLY | EXPERIMENTAL),
    legacy("getattach", REPLY),
    legacy("getattachnames", REPLY | EXPERIMENTAL),
    legacy("getcam_avdist", REPLY | EXPERIMENTAL),
    legacy("getcam_avdistmin", REPLY | EXPERIMENTAL),
    legacy("getcam_avdistmax", REPLY | EXPERIMENTAL),
    legacy("getcam_fov", REPLY | EXPERIMENTAL),
    legacy("getcam_fovmin", REPLY | EXPERIMENTAL),
    legacy("getcam_fovmax", REPLY | EXPERIMENTAL),
    legacy("getcam_textures", REPLY | EXPERIMENTAL),
    legacy("getcommand", REPLY),
    legacy("getgroup", REPLY),
    legacy("getheightoffset", REPLY),
    legacy("getinv", REPLY),
    legacy("getinvworn", REPLY),
    legacy("getoutfit", REPLY),
    legacy("getoutfitnames", REPLY | EXPERIMENTAL),
    legacy("getpath", REPLY),
    legacy("getpathnew", REPLY),
    legacy("getremattachnames", REPLY | EXPERIMENTAL),
    legacy("getremoutfitnames", REPLY | EXPERIMENTAL),
    legacy("getsitid", REPLY),
    legacy("getstatus", REPLY),
    legacy("getstatusall", REPLY),
    version("version", VersionKind::Life),
    version("versionnew", VersionKind::Love),
    version("versionnum", VersionKind::Numeric),
];

/// RlvBehaviourDictionary::getCommands: every entry whose type matches `kind`
/// (0, RLV_TYPE_UNKNOWN, matches all), in order and with the duplicates of a
/// name registered for several types; a strict entry adds its "_sec" name
/// right after it. `filter` is a substring match, as `std::string::find`.
pub(super) fn commands(filter: &str, kind: u8, experimental: bool) -> Vec<String> {
    let mut list = Vec::new();
    for &Row { name, flags, .. } in ENTRIES {
        if !experimental && flags & EXPERIMENTAL != 0 {
            continue;
        }
        if kind != 0 && flags & kind == 0 {
            continue;
        }
        if name.contains(filter) {
            list.push(name.to_owned());
        }
        if flags & STRICT != 0 {
            let strict = format!("{name}_sec");
            if strict.contains(filter) {
                list.push(strict);
            }
        }
    }
    list
}

#[test]
fn rlva_catalogue_rows_are_unambiguous() {
    let mut seen = std::collections::BTreeSet::new();
    for row in ENTRIES {
        let name = row.name;
        assert!(seen.insert((name, row.flags & (ADD | FORCE | REPLY))), "{name}");
        let target = super::canonical(name);
        assert_eq!(super::canonical(target), target);
        let kind = version_kind(&name.to_ascii_uppercase());
        assert_eq!(kind.map(Route::Version).unwrap_or(Route::Legacy), row.route);
    }
    assert_eq!(version_kind("version_sec"), None);
    assert_eq!(version_kind("versionnumber"), None);
    assert_eq!(commands("version", REPLY, true), ["version", "versionnew", "versionnum"]);
}

#[test]
fn rlva_versions_have_one_authority() {
    for row in ENTRIES {
        if let Route::Version(_) = row.route {
            assert!(!super::QUERIES.contains(&row.name));
            assert!(!super::FORCES.contains(&row.name));
            assert!(!super::RESTRICTIONS.contains(&row.name));
        }
    }
}
