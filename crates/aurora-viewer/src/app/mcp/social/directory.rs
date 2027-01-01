// Original copyright notices of the code this file ports or follows, from the
// Firestorm sources (indra/):
//   [Firestorm] newview/idsearchmodel.cpp
//     No copyright line, originally LGPL 2.1
//     with changes by Five (Idyll viewer, the MCP tools)
// Firestorm's changes to these sources: Copyright (C) The Phoenix Firestorm
// Project, Inc. Translated to Rust and modified by the Aurora Viewer
// contributors from October 2026 on (dates in the Git history). LGPL 2.1 code
// is distributed here under GPL-3.0-or-later.
// See NOTICE.md.

use super::*;
use aurora_net::{
    NetEvent,
    search::{self, DirQuery, DirRows, PeopleSearch},
};

fn query(app: &App, name: &str, a: &Value) -> Result<DirQuery, Error> {
    let preferences = &app.settings.search;
    let access = app.world.agent_access();
    let text = a["query"].as_str().unwrap_or_default().trim();
    if name != "search.land" && !(3..=255).contains(&text.chars().count()) {
        return Err(invalid("A directory query needs 3 to 255 characters"));
    }
    let result = match name {
        "search.people" => match search::people_query(text) {
            Ok(PeopleSearch::Query(query)) => Ok(query),
            _ => return Err(invalid("Use people.getNames for a UUID")),
        },
        "search.groups" => search::groups_query(text, preferences.group_maturity, access),
        "search.classifieds" => search::classifieds_query(text, preferences.classifieds.ratings(), 0),
        "search.events" => search::events_query(text, preferences.events.ratings(), search::EventsMode::Current, 0, access),
        "search.places" => search::places_query(text, preferences.places.ratings(), search::PLACE_CATEGORY_ANY, access),
        "search.land" => {
            let number = |key: &str| {
                a.get(key).map_or(Ok(0), |v| {
                    v.as_u64()
                        .and_then(|n| i32::try_from(n).ok())
                        .ok_or_else(|| invalid("Invalid price or area"))
                })
            };
            search::land_query(
                preferences.land.ratings(),
                search::LandFilter {
                    ascending: true,
                    sort: search::LandSort::Price,
                    price: number("max_price")?,
                    area: number("min_area")?,
                    limit_price: a.get("max_price").is_some(),
                    limit_area: a.get("min_area").is_some(),
                    ..Default::default()
                },
                access,
            )
        }
        _ => return Err(missing("Unknown directory tool")),
    };
    result.map_err(|_| invalid("Query rejected by directory or maturity settings"))
}

// Only the query we started can complete this call. Never drive the visible
// Search panel or consume its replies.
pub(in crate::app::mcp) fn observe(event: &NetEvent, state: &mut Value) {
    let NetEvent::DirReply(reply) = event else { return };
    if state.get("query_id").and_then(Value::as_str).and_then(|v| Uuid::parse_str(v).ok()) != Some(reply.query_id) {
        return;
    }
    let mut rows = Vec::new();
    match &reply.rows {
        DirRows::People(items) => {
            for p in items.iter().filter(|p| !p.id.is_nil()) {
                rows.push(json!({"id":p.id,"name":crate::world::social::format_name(&p.first_name,&p.last_name)}));
            }
        }
        DirRows::Groups(items) => {
            for g in items.iter().filter(|g| !g.id.is_nil()) {
                rows.push(json!({"id":g.id,"name":g.name,"members":g.members}));
            }
        }
        DirRows::Places(items) => {
            for p in items.iter().filter(|p| !p.parcel.is_nil()) {
                rows.push(json!({"parcel_id":p.parcel,"name":p.name,"dwell":p.dwell,"for_sale":p.for_sale,"auction":p.auction}));
            }
        }
        DirRows::Land(items) => {
            for p in items.iter().filter(|p| !p.parcel.is_nil()) {
                rows.push(
                    json!({"parcel_id":p.parcel,"name":p.name,"auction":p.auction,"for_sale":p.for_sale,"price":p.price,"area":p.area}),
                );
            }
        }
        DirRows::Events(items) => {
            for ev in items.iter().filter(|ev| ev.id != 0) {
                rows.push(json!({"event_id":ev.id,"name":ev.name,"date":ev.date,"unix_time":ev.unix_time,"owner_id":ev.owner}));
            }
        }
        DirRows::Classifieds(items) => {
            for c in items.iter().filter(|c| !c.id.is_nil()) {
                rows.push(json!({"classified_id":c.id,"name":c.name,"creation_date":c.creation_date,"price":c.price}));
            }
        }
    }
    let Some(results) = state["results"].as_array_mut() else { return };
    results.extend(rows.into_iter().take(100usize.saturating_sub(results.len())));
    state["answered"] = json!(true);
}

pub(super) fn poll(app: &mut App, name: &str, a: &Value, state: &mut Value, ms: u64) -> Option<Reply> {
    if state["query_id"].is_null() {
        let query = match query(app, name, a) {
            Ok(q) => q,
            Err(e) => return Some(Err(e)),
        };
        let id = Uuid::new_v4();
        state["query_id"] = json!(id);
        state["results"] = json!([]);
        app.send(NetCommand::DirQuery { id, start: 0, query });
        return None;
    }
    if state["answered"] != true {
        if ms > 18000 {
            return Some(Err(busy("Directory did not reply")));
        }
        return None;
    }
    let count = state["results"].as_array()?.len();
    if state["count"].as_u64() != Some(count as u64) {
        state["count"] = json!(count);
        state["last"] = json!(ms);
        return None;
    }
    if ms.saturating_sub(state["last"].as_u64()?) < 300 {
        return None;
    }
    let resolved = state["resolved"].as_u64().unwrap_or(0) as usize;
    let rows = state["results"].as_array_mut()?;
    let mut waiting = false;
    for (i, row) in rows.iter_mut().enumerate() {
        if let Some(n) = row["name"].as_str() {
            row["name"] = json!(app.world.rlva_filter_text(n));
        }
        match name {
            "search.people" => {
                if let Ok(person) = id(row, "id")
                    && !app.world.rlva_can_name(person)
                {
                    *row = json!({"hidden":true});
                }
            }
            "search.events" => {
                if let Ok(owner) = id(row, "owner_id")
                    && !app.world.rlva_can_name(owner)
                {
                    row["owner_id"] = Value::Null;
                }
            }
            "search.places" => {
                if let Ok(parcel) = id(row, "parcel_id") {
                    if let Some(p) = app.world.profiles.parcels.get(&parcel) {
                        let g = p.global;
                        let pos = glam::vec3(
                            g.x.round().rem_euclid(256.) as f32,
                            g.y.round().rem_euclid(256.) as f32,
                            g.z.round() as f32,
                        );
                        row["region"] = json!(p.sim_name);
                        row["global_position"] = json!(g.to_array());
                        row["local_position"] = json!(pos.to_array());
                        row["slurl"] = json!(crate::slurl::make(&p.sim_name, pos));
                    } else if ms < 15000 {
                        waiting = true;
                        if i >= resolved {
                            app.send(NetCommand::ParcelInfoRequest(parcel));
                        }
                    } else {
                        row["incomplete"] = json!(true);
                    }
                }
            }
            _ => {}
        }
    }
    if waiting {
        state["resolved"] = json!(count);
        return None;
    }
    let results = state["results"].take();
    Some(Ok(json!({"query_id":state["query_id"],"results":results})))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn separate_directory_requests_cannot_read_each_others_results() {
        let id = Uuid::from_u128(2);
        let event = NetEvent::DirReply(Box::new(search::DirReply {
            query_id: id,
            status: None,
            rows: DirRows::People(vec![]),
        }));
        let mut state = json!({"query_id":Uuid::from_u128(3),"results":[]});
        observe(&event, &mut state);
        assert!(state["answered"].is_null());
        state["query_id"] = json!(id);
        observe(&event, &mut state);
        assert_eq!(state["answered"], true);
        assert_eq!(state["results"], json!([]));
    }
}
