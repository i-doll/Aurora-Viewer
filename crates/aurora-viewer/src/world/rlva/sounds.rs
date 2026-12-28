// Original copyright notices of the code this file ports or follows, from
// Idyll (a Firestorm fork) and the Firestorm sources (indra/):
//   [Firestorm] newview/rlvactions.cpp, newview/rlvhelper.cpp
//     Copyright (c) 2009-2020, Kitty Barnett
//     originally LGPL 2.1
//     with changes by Trish (FS:Trish, sound restrictions) and Five
//     (Amalthea Skydancer) (RLVa:ID, sound taper)
// Firestorm's changes to these sources: Copyright (C) The Phoenix Firestorm
// Project, Inc. Translated to Rust and modified by the Aurora Viewer
// contributors from October 2026 on (dates in the Git history). LGPL 2.1 code
// is distributed here under GPL-3.0-or-later.
// See NOTICE.md.

//! What `@worldsounds`, `@soundothers` and `@soundself` leave audible. Port
//! of Idyll's RlvActions::getSoundGain and getSoundTaperGain
//! (indra/newview/rlvactions.cpp), originally LGPL 2.1.
use super::{Rlva, canonical, numeric};
use crate::world::World;
use crate::world::objects::MAX_PARENT_DEPTH;
use glam::Vec3;
use uuid::Uuid;

/// Full at the ear, half at half the radius, silent at its edge, without a
/// step at either end.
fn taper(distance: f32, radius: f32) -> f32 {
    if radius <= 0.0 || distance >= radius {
        return 0.0;
    }
    0.5 * (1.0 + (std::f32::consts::PI * distance / radius).cos())
}

impl Rlva {
    /// How far the restricted sounds still carry, and the object that says
    /// so. An object that restricts them without a distance leaves none,
    /// whatever distance another one gives. None: not restricted.
    pub(super) fn sound_radius(&self, behaviour: &str) -> Option<(f32, Uuid)> {
        if !self.enabled {
            return None;
        }
        self.view()
            .rules
            .iter()
            .filter_map(|(id, rules)| {
                let mut held = false;
                let mut nearest: Option<f32> = None;
                for r in rules.iter().filter(|r| canonical(&r.behaviour) == behaviour && r.general()) {
                    held = true;
                    if let Some(distance) = numeric::stof(&r.option).filter(|d| !d.is_nan()) {
                        nearest = Some(nearest.map_or(distance, |n| n.min(distance)));
                    }
                }
                held.then(|| (nearest.unwrap_or(0.0).max(0.0), *id))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
    }

    fn sound_gain(&self, behaviour: &str, exceptions: &[Uuid], distance: f32) -> f32 {
        let Some((radius, _)) = self.sound_radius(behaviour) else {
            return 1.0;
        };
        if exceptions
            .iter()
            .any(|id| !id.is_nil() && self.is_exception(behaviour, &id.to_string()))
        {
            return 1.0;
        }
        taper(distance, radius)
    }

    fn restricts_sounds(&self) -> bool {
        ["worldsounds", "soundothers", "soundself"].iter().any(|b| self.has(b))
    }
}

impl World {
    /// The gain RLVa leaves a sound of `source`: 1 unless it is restricted, 0
    /// when it must not play. The distance is to the object, or to the avatar
    /// that wears it; `at`, where the sound plays, only stands in for a
    /// source that is not loaded.
    pub fn rlva_sound_gain(&self, source: &Uuid, owner: &Uuid, at: Vec3) -> f32 {
        if !self.rlva.restricts_sounds() {
            return 1.0;
        }
        let distance = |p: Vec3| p.distance(self.agent.position);
        let place = |idx: usize| crate::scene::Scene::object_transform_unshifted(self, idx, std::time::Instant::now()).map(|(p, _, _)| p);
        // (an avatar whose place is not known is out of any range)
        let avatar = |id: Uuid, position: Option<Vec3>, exceptions: &[Uuid]| {
            let behaviour = if id == self.agent_id { "soundself" } else { "soundothers" };
            self.rlva
                .sound_gain(behaviour, exceptions, position.map_or(f32::INFINITY, distance))
        };
        let Some(idx) = self.objects.index_of_uuid(source) else {
            return if !owner.is_nil() && source == owner {
                let around = |region: &aurora_net::RegionHandle| super::super::radar::coarse_in(self, *region).find(|(id, ..)| id == owner);
                avatar(*owner, self.coarse.keys().find_map(around).map(|(_, p, _)| p), &[*owner])
            } else {
                self.rlva.sound_gain("worldsounds", &[*source], distance(at))
            };
        };
        if self.hud_root(idx).is_some() {
            return 1.0;
        }
        // up to the avatar that wears it, else to the linkset's root
        let mut root = idx;
        for _ in 0..MAX_PARENT_DEPTH {
            let Some(o) = self.objects.get(root) else { break };
            if o.is_avatar() {
                return avatar(o.full_id, place(root), &[o.full_id]);
            }
            let Some(parent) = self.objects.parent_of(o) else { break };
            if let Some(wearer) = self.objects.get(parent).filter(|p| p.is_avatar()) {
                return avatar(wearer.full_id, place(parent), &[*source, o.full_id, wearer.full_id]);
            }
            root = parent;
        }
        // worn by an avatar not loaded yet: its owner's, at no known distance
        if let Some(worn) = [idx, root]
            .into_iter()
            .filter_map(|i| self.objects.get(i))
            .find(|o| o.is_attachment())
        {
            if (31..=38).contains(&worn.attachment_point()) {
                return 1.0;
            }
            return avatar(*owner, None, &[*source, worn.full_id, *owner]);
        }
        let seat = self
            .objects
            .index_of_uuid(&self.agent_id)
            .and_then(|i| self.objects.get(i))
            .and_then(|me| self.objects.parent_of(me))
            .map(|i| self.objects.linkset_root(i));
        if seat == Some(root) {
            return 1.0;
        }
        let root = self.objects.get(root).map_or(Uuid::nil(), |o| o.full_id);
        self.rlva
            .sound_gain("worldsounds", &[*source, root], distance(place(idx).unwrap_or(at)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COLLAR: Uuid = Uuid::from_u128(1);
    const CUFFS: Uuid = Uuid::from_u128(2);

    fn held(rules: &[(Uuid, &str)]) -> Rlva {
        let mut rlva = Rlva::default();
        rlva.configure(true);
        for (id, text) in rules {
            assert!(rlva.receive(&aurora_net::ChatMessage {
                from_name: "Fixture".into(),
                source_id: *id,
                owner_id: Uuid::nil(),
                source_type: aurora_net::ChatSourceType::Object,
                chat_type: aurora_net::ChatType::OwnerSay,
                region: None,
                position: Vec3::ZERO,
                message: (*text).into(),
            }));
        }
        rlva
    }

    #[test]
    fn the_taper_is_full_at_the_ear_and_silent_at_the_edge() {
        assert_eq!(taper(0.0, 10.0), 1.0);
        assert!((taper(5.0, 10.0) - 0.5).abs() < 1e-6);
        assert_eq!(taper(10.0, 10.0), 0.0);
        assert_eq!(taper(0.0, 0.0), 0.0);
    }

    #[test]
    fn a_bare_rule_wins_over_another_objects_distance() {
        assert_eq!(held(&[]).sound_radius("worldsounds"), None);
        let near = held(&[(COLLAR, "@worldsounds:20=n"), (CUFFS, "@worldsounds:8=n")]);
        assert_eq!(near.sound_radius("worldsounds"), Some((8.0, CUFFS)));
        let bare = held(&[(COLLAR, "@worldsounds:20=n"), (CUFFS, "@worldsounds=n")]);
        assert_eq!(bare.sound_radius("worldsounds"), Some((0.0, CUFFS)));
        // a distance relaxes the rule of the object that gives it
        let both = held(&[(COLLAR, "@worldsounds=n"), (COLLAR, "@worldsounds:20=n")]);
        assert_eq!(both.sound_radius("worldsounds"), Some((20.0, COLLAR)));
    }

    #[test]
    fn an_exception_leaves_its_source_audible() {
        let id = Uuid::from_u128(77);
        let rlva = held(&[(COLLAR, "@soundothers=n"), (COLLAR, &format!("@soundothers:{id}=add"))]);
        assert_eq!(rlva.sound_gain("soundothers", &[id], 5.0), 1.0);
        assert_eq!(rlva.sound_gain("soundothers", &[Uuid::from_u128(78)], 5.0), 0.0);
        assert_eq!(rlva.sound_gain("worldsounds", &[], 5.0), 1.0);
    }
}
