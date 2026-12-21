// Original copyright notices of the code this file ports or follows, from the
// Second Life viewer and Firestorm sources (indra/):
//   newview/fsfloaternearbychat.cpp, newview/fsnearbychathub.cpp
//     Copyright (C) 2010, Linden Research, Inc.
//     Copyright (C) 2012, Zi Ree @ Second Life
//     originally LGPL 2.1 only
// Firestorm's changes to these sources: Copyright (C) The Phoenix Firestorm
// Project, Inc. Translated to Rust and modified by the Aurora Viewer
// contributors from October 2026 on (dates in the Git history). LGPL 2.1 code
// is distributed here under GPL-3.0-or-later.
// See NOTICE.md.

use super::*;
use crate::world::ChatLine;
use crate::world::contact_sets::Visuals;

#[test]
fn contact_visuals_chat_colours_are_independent_and_reset_to_original() {
    let mut world = World::new(std::sync::Arc::new(crate::scene::avatar::AvatarLibrary::load()));
    let id = uuid::Uuid::from_u128(10);
    let p = crate::theme::Theme::default().palette();
    let family = egui::FontFamily::Proportional;
    let mut line = ChatLine {
        time: std::time::SystemTime::now(),
        from: "Example".into(),
        text: "Hello".into(),
        kind: ChatKind::Local(ChatType::Normal),
        source: id,
        origin: Origin::Live,
        blocked: false,
        beyond_range: false,
        speaker: Default::default(),
        private_history: false,
    };
    let job = |world: &World, line: &ChatLine, look| {
        line_job(
            &egui::Context::default(),
            line,
            &p,
            world,
            &mut HashSet::new(),
            540.0,
            12.0,
            false,
            look,
        )
    };
    let baseline = job(&world, &line, JobLook::Pill(&family)).job;
    let sets = &mut world.contact_sets;
    sets.add_set("Names");
    sets.add_set("Messages");
    sets.add_to_set(&[id], "Names", |_| false);
    sets.add_to_set(&[id], "Messages", |_| false);
    sets.set_color("Names", [0.6, 0.2, 0.8, 1.0]);
    sets.set_color("Messages", [0.2, 0.8, 0.5, 1.0]);
    sets.set_visuals(
        "Names",
        Visuals {
            chat_name: true,
            ui_name: true,
            ..Default::default()
        },
    );
    sets.set_visuals(
        "Messages",
        Visuals {
            chat_text: true,
            minimap: true,
            ..Default::default()
        },
    );
    let name = crate::ui::colors::set_color([0.6, 0.2, 0.8, 1.0]);
    let text = crate::ui::colors::set_color([0.2, 0.8, 0.5, 1.0]);
    for kind in [ChatKind::Local(ChatType::Normal), ChatKind::Im] {
        line.kind = kind;
        for look in [JobLook::Line, JobLook::Pill(&family)] {
            let rendered = job(&world, &line, look).job;
            assert_eq!(rendered.sections.first().unwrap().format.color, name);
            assert_eq!(rendered.sections.last().unwrap().format.color, text);
        }
        assert_eq!(crate::ui::colors::chat_color(&line, &world), text);
    }
    assert_eq!(crate::ui::colors::resident_name(&world, &id, p.ink), name);
    assert_eq!(crate::ui::colors::map_color(&world, &id, "Example"), text);
    let classic = crate::ui::colors::tag_color(&world, &id, "Example", false);
    line.kind = ChatKind::Object(ChatType::Normal);
    assert_eq!(crate::ui::colors::contact_chat_color(&line, &world), None);
    assert_eq!(crate::ui::colors::contact_sender_color(&line, &world), None);
    world.rlva_configure(true);
    world.rlva.preferences.link_relayed_chat = true;
    // Exercise the actual OwnerSay receive path. Pre-marking this as a
    // relay would miss a failure to match privately repeated speech.
    world.agent_id = uuid::Uuid::from_u128(1);
    world.main_region = Some(crate::demo::HANDLE);
    world.agent.position = glam::Vec3::splat(30.0);
    // A resident can speak before radar has loaded and before the display
    // name arrives. The object repeats a transformed line under that name.
    world.social.avatar_names.on_legacy(id, "Account", "Resident");
    world.apply(aurora_net::NetEvent::Chat(aurora_net::ChatMessage {
        source_type: aurora_net::ChatSourceType::Agent,
        source_id: id,
        owner_id: id,
        from_name: "Account Resident".into(),
        chat_type: ChatType::Normal,
        region: world.main_region,
        position: world.agent.position,
        message: "Original speech".into(),
    }));
    let object = uuid::Uuid::from_u128(12);
    world.apply(aurora_net::NetEvent::Chat(aurora_net::ChatMessage {
        source_type: aurora_net::ChatSourceType::Object,
        source_id: object,
        owner_id: world.agent_id,
        from_name: line.from.clone(),
        chat_type: ChatType::OwnerSay,
        region: world.main_region,
        position: world.agent.position,
        message: "A transformed message".into(),
    }));
    assert_eq!(world.relayed_resident(world.chat.back().unwrap()), None);
    world.apply(aurora_net::NetEvent::DisplayNames {
        names: vec![aurora_net::AvatarNameData {
            id,
            username: "account".into(),
            display_name: line.from.clone(),
            legacy_first: "Account".into(),
            legacy_last: "Resident".into(),
            ..Default::default()
        }],
        bad_ids: vec![],
        max_age: None,
    });
    let relay = world.chat.back().unwrap();
    assert_eq!(relay.kind, ChatKind::Object(ChatType::OwnerSay));
    assert_eq!(world.relayed_resident(relay), Some(id));
    assert_eq!(world.chat_object(relay).unwrap().id, object);
    assert_eq!(crate::ui::colors::contact_sender_color(relay, &world), Some(name));
    assert_eq!(message_color(relay, &p, &world), text);
    for look in [JobLook::Line, JobLook::Pill(&family)] {
        let rendered = job(&world, relay, look);
        if matches!(look, JobLook::Line) {
            assert!(matches!(rendered.sender, Some((_, Sender::Avatar(avatar))) if avatar == id));
        }
        assert_eq!(rendered.links, vec![(0..7, Link::Agent(id))]);
        let tag = rendered.object_tag.unwrap();
        assert_eq!(tag.start, 7);
        assert_eq!(
            rendered.job.text.chars().skip(tag.start).take(tag.len()).collect::<String>(),
            aurora_i18n::tr!("ui-chat-tag-object")
        );
        assert_eq!(rendered.job.sections.first().unwrap().format.color, name);
        assert_eq!(rendered.job.sections.last().unwrap().format.color, text);
    }
    world.rlva.preferences.link_relayed_chat = false;
    let unlinked = job(&world, relay, JobLook::Line);
    assert!(matches!(unlinked.sender, Some((_, Sender::Object))));
    assert!(unlinked.links.is_empty());
    world.contact_sets.set_visuals("Names", Visuals::default());
    world.contact_sets.set_visuals("Messages", Visuals::default());
    assert_eq!(crate::ui::colors::tag_color(&world, &id, "Example", false), classic);
    line.kind = ChatKind::Local(ChatType::Normal);
    let reset = job(&world, &line, JobLook::Pill(&family)).job;
    assert_eq!(reset.text, baseline.text);
    assert_eq!(
        reset.sections.iter().map(|s| s.format.color).collect::<Vec<_>>(),
        baseline.sections.iter().map(|s| s.format.color).collect::<Vec<_>>()
    );
}
