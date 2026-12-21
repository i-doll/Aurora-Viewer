// Original copyright notices of the code this file ports or follows, from the
// Firestorm sources (indra/):
//   [Firestorm, Five's custom fork] newview/idmcptools_movement.cpp
//     No copyright line, originally LGPL 2.1
// See NOTICE.md.

//! Incremental ground routing on loaded scene geometry. Keep the planner
//! separate from the native movement controller, one bounded batch per frame.
use super::*;
use glam::{IVec2, Vec3};
use std::{cmp::Reverse, collections::BinaryHeap};

const STEP: f32 = 0.8;
const PAD: i32 = 6;
const MAX_SIDE: i32 = 56;
const HEIGHTS: [f32; 2] = [0.35, 0.95];
const LEG_STOP: f32 = 0.4;

trait Surfaces {
    fn ray(&self, start: Vec3, end: Vec3) -> Option<Vec3>;
    fn terrain(&self, point: Vec3) -> Option<f32>;
    fn floor(&self, p: Vec3) -> Option<f32> {
        let margin = (STEP + 0.4) * Vec3::Z;
        self.ray(p + margin, p - margin)
            .map(|v| v.z)
            .or_else(|| self.terrain(p))
            .filter(|z| (z - p.z).abs() <= STEP)
    }
    fn clear(&self, a: Vec3, b: Vec3) -> bool {
        HEIGHTS.into_iter().all(|z| self.ray(a + Vec3::Z * z, b + Vec3::Z * z).is_none())
    }
}
impl Surfaces for App {
    fn ray(&self, a: Vec3, b: Vec3) -> Option<Vec3> {
        self.scene.walk_segment(&self.world, &self.build, a, b)
    }
    fn terrain(&self, p: Vec3) -> Option<f32> {
        self.world.ground_height(p)
    }
}

fn probe(app: &App) -> Reply {
    if app.world.rlva.has("showloc") {
        return Err(blocked(app, "showloc"));
    }
    let start = app.world.agent.position;
    let floor = app.ray(start + Vec3::Z, start - 3. * Vec3::Z);
    let at = floor.unwrap_or(start);
    let north = at + Vec3::Y * 3.;
    let next = app.ray(north + Vec3::Z, north - Vec3::Z);
    let chest = at + 0.95 * Vec3::Z;
    Ok(json!({"pathfind_probe":true,"diag":{
        "start_global":(actions::origin(app)?+start.as_dvec3()).to_array(),
        "floor_ray_hit":floor.is_some(),"floor_ray_z":floor.map(|v|v.z),
        "land_height":app.terrain(start),"cell_3m_floor_hit":next.is_some(),"cell_3m_floor_z":next.map(|v|v.z),
        "horiz_4m_north_blocked":app.ray(chest,chest+4.*Vec3::Y).is_some()
    }}))
}

#[derive(Clone)]
struct Cell {
    cost: i32,
    previous: Option<usize>,
    z: f32,
    closed: bool,
}

struct Plan {
    start: Vec3,
    goal: Vec3,
    size: IVec2,
    offset: IVec2,
    last: usize,
    cells: Vec<Cell>,
    open: BinaryHeap<Reverse<(i32, usize)>>,
}
impl Plan {
    fn new(start: Vec3, goal: Vec3) -> Result<Self, Error> {
        let delta = (goal - start).truncate();
        if !start.is_finite() || !goal.is_finite() || delta.abs().max_element() > (MAX_SIDE - 2 * PAD) as f32 {
            return Err(invalid("Target is too far for pathfinding"));
        }
        // Anchor the first cell at the actual feet, not half a cell further
        // into the room. The final cell uses the exact requested X/Y.
        let steps = delta.round().as_ivec2();
        let pad = IVec2::splat(PAD);
        let size = steps.abs() + 2 * pad + IVec2::ONE;
        let offset = pad - steps.min(IVec2::ZERO);
        let idx = |p: IVec2| (p.x + p.y * size.x) as usize;
        let first = idx(offset);
        let last = idx(offset + steps);
        let mut cells = vec![
            Cell {
                cost: i32::MAX,
                previous: None,
                z: 0.,
                closed: false
            };
            (size.x * size.y) as usize
        ];
        cells[first].cost = 0;
        cells[first].z = start.z;
        Ok(Self {
            start,
            goal,
            size,
            offset,
            last,
            cells,
            open: BinaryHeap::from([Reverse((0, first))]),
        })
    }
    fn xy(&self, i: usize) -> IVec2 {
        IVec2::new(i as i32 % self.size.x, i as i32 / self.size.x)
    }
    fn point(&self, i: usize, z: f32) -> Vec3 {
        if i == self.last {
            return self.goal.with_z(z);
        }
        (self.start.truncate() + (self.xy(i) - self.offset).as_vec2()).extend(z)
    }
    fn index(&self, p: IVec2) -> Option<usize> {
        (p.cmpge(IVec2::ZERO).all() && p.cmplt(self.size).all()).then_some((p.x + self.size.x * p.y) as usize)
    }
    fn route(&self) -> Vec<Vec3> {
        let mut path = Vec::new();
        let mut cursor = self.last;
        while let Some(prev) = self.cells[cursor].previous {
            path.push(self.point(cursor, self.cells[cursor].z));
            cursor = prev;
        }
        path.reverse();
        // Keep turns and changes of slope. Collinear runs have already had
        // every edge tested and can be walked in a single leg.
        let mut result = Vec::new();
        let mut last = self.start;
        for (i, &p) in path.iter().enumerate() {
            if path
                .get(i + 1)
                .is_some_and(|&next| (next - p).normalize_or_zero().dot((p - last).normalize_or_zero()) > 0.99999)
            {
                continue;
            }
            result.push(p);
            last = p;
        }
        result
    }
    fn pass(&mut self, scene: &impl Surfaces) -> Result<Option<Vec<Vec3>>, Error> {
        // At most 8 neighbours x 3 rays per expansion, plus a soft CPU
        // deadline for complex mesh scenes. Four cardinal edges first,
        // then diagonals only if both adjacent cardinal edges are clear.
        let began = Instant::now();
        for _ in 0..29 {
            let Some(Reverse((_, i))) = self.open.pop() else {
                return Err(missing("No walkable route"));
            };
            if i == self.last {
                let mut path = self.route();
                if path.is_empty() && self.start.truncate() != self.goal.truncate() {
                    let target = self.goal.with_z(self.start.z);
                    let Some(z) = scene.floor(target) else {
                        return Err(missing("No walkable floor"));
                    };
                    if !scene.clear(self.start, target.with_z(z)) {
                        return Err(missing("No walkable route"));
                    }
                    path.push(target.with_z(z))
                }
                return Ok(Some(path));
            }
            if self.cells[i].closed {
                continue;
            }
            self.cells[i].closed = true;
            let from = self.point(i, self.cells[i].z);
            let pos = self.xy(i);
            let directions = [IVec2::X, IVec2::Y, IVec2::NEG_X, IVec2::NEG_Y];
            let mut clear = [false; 4];
            for k in 0..8 {
                let diagonal = k >= 4;
                let j = k % 4;
                let mut step = directions[j];
                if diagonal {
                    if !clear[j] || !clear[(j + 1) % 4] {
                        continue;
                    }
                    step += directions[(j + 1) % 4];
                }
                let Some(next) = self.index(pos + step) else { continue };
                let test = self.point(next, from.z);
                let Some(z) = scene.floor(test) else { continue };
                if !scene.clear(from, test.with_z(z)) {
                    continue;
                }
                if !diagonal {
                    clear[j] = true
                }
                let cost = self.cells[i].cost + if diagonal { 14 } else { 10 };
                let cell = &mut self.cells[next];
                if cell.closed || cost >= cell.cost {
                    continue;
                }
                cell.cost = cost;
                cell.z = z;
                cell.previous = Some(i);
                let left = (self.xy(self.last) - (pos + step)).abs();
                let heuristic = 10 * left.max_element() + 4 * left.min_element();
                self.open.push(Reverse((cost + heuristic, next)));
            }
            if began.elapsed() >= Duration::from_millis(2) {
                break;
            }
        }
        Ok(None)
    }
}

#[derive(Default)]
pub(super) struct State(Option<Walk>);

struct Walk {
    key: Uuid,
    region: Option<u64>,
    origin: Vec3,
    goal: Vec3,
    stop: f32,
    flying: bool,
    routed: bool,
    plan: Option<Plan>,
    route: Vec<Vec3>,
    leg: usize,
    claimed: Option<Instant>,
    deadline: Instant,
}

impl Walk {
    fn owns(&self, app: &App) -> bool {
        app.autopilot.as_ref().is_some_and(|p| Some(p.started) == self.claimed)
    }
    fn cancel(&self, app: &mut App) {
        if self.owns(app) {
            app.stop_autopilot(true)
        }
    }
    fn report(&self, app: &App, status: &str) -> Value {
        let mut result = json!({"status":status,"arrived":status=="arrived","waypoints":self.route.len()});
        if !app.world.rlva.has("showloc") && app.world.main_region == self.region {
            result["distance"] = json!(app.world.agent.position.distance(self.goal));
        }
        result
    }
    fn advance(&mut self, app: &mut App) -> Result<Option<Value>, Error> {
        let at = app.world.agent.position;
        if Instant::now() >= self.deadline {
            return Ok(Some(self.report(app, "timeout")));
        }
        if app.world.main_region != self.region
            || app.world.teleporting
            || app.world.agent.is_sitting()
            || (app.autopilot.is_some() && !self.owns(app))
            || (!self.flying && app.world.agent.flying)
        {
            return Ok(Some(self.report(app, "stopped")));
        }
        if self.flying && app.world.rlva.has("fly") {
            return Err(blocked(app, "fly"));
        }
        if let Some(plan) = self.plan.as_mut() {
            let input = &app.input;
            if input.forward
                || input.back
                || input.turn_left
                || input.turn_right
                || input.strafe_left
                || input.strafe_right
                || input.up
                || input.down
                || input.stop
                || at.distance(self.origin) > 0.5
            {
                return Ok(Some(self.report(app, "stopped")));
            }
            let Some(path) = plan.pass(app)? else { return Ok(None) };
            self.route = path;
            self.deadline = Instant::now() + Duration::from_secs(120);
            self.plan = None;
        }
        if self.owns(app) {
            return Ok(None);
        }
        if self.claimed.take().is_some() {
            let last = self.leg + 1 == self.route.len();
            let delta = at - self.route[self.leg];
            let reach = if last { self.stop } else { LEG_STOP };
            let distance = if self.flying { delta.length() } else { delta.truncate().length() };
            if distance > reach + 0.15 || self.routed && (delta.z - app.pelvis_to_foot()).abs() > 1.2 {
                return Ok(Some(self.report(app, "stopped")));
            }
            self.leg += 1;
        }
        let Some(&destination) = self.route.get(self.leg) else {
            return Ok(Some(self.report(app, "arrived")));
        };
        let last = self.leg + 1 == self.route.len();
        if self.flying {
            let flying = app.world.agent.flying;
            if !flying && !crate::autopilot::can_takeoff(&app.world) {
                return Err(denied("Flying unavailable"));
            }
            let mut pilot = crate::autopilot::AutoPilot::avatar(at, destination, None, flying, Instant::now());
            // Ask the normal controller for takeoff so region policy and
            // native movement locks are applied in update_autopilot.
            if let Some(flight) = pilot.avatar_flight.as_mut() {
                flight.flying = Some(true)
            }
            app.autopilot = Some(pilot);
        } else {
            let floor = if self.routed {
                destination
            } else {
                destination - Vec3::Z * app.pelvis_to_foot()
            };
            app.walk_to(floor, false);
        }
        let pilot = app.autopilot.as_mut().ok_or_else(|| denied("Walking unavailable"))?;
        pilot.set_mcp_stop_distance(if last { self.stop } else { LEG_STOP });
        self.claimed = Some(pilot.started);
        Ok(None)
    }
}

pub(super) fn begin(app: &mut App, a: &Value) -> Reply {
    if a["probe"] == true {
        return probe(app);
    }
    let goal = actions::target(app, a)?;
    if !goal.is_finite() {
        return Err(invalid("Destination unavailable"));
    }
    if app.world.agent.is_sitting() {
        return Err(denied("Stand before walking"));
    }
    if app.autopilot.is_some() || app.mcp.walk.0.is_some() || app.world.teleporting {
        return Err(busy("Movement already in progress"));
    }
    let origin = app.world.agent.position;
    let routed = a["pathfind"] == true;
    let flying = !routed && a["fly"] == true;
    if app.world.agent.flying && !flying {
        return Err(denied("Land before walking"));
    }
    let stop = a["stop_distance"].as_f64().unwrap_or(1.5).clamp(0.1, 128.) as f32;
    let key = Uuid::new_v4();
    let plan = if routed {
        let feet = app
            .ray(origin + Vec3::Z, origin - Vec3::Z * 3.)
            .map(|p| p.z)
            .or_else(|| app.terrain(origin).filter(|z| (origin.z - z).abs() < 3.))
            .unwrap_or(origin.z - app.pelvis_to_foot());
        Some(Plan::new(origin.with_z(feet), goal)?)
    } else {
        None
    };
    app.mcp.walk.0 = Some(Walk {
        key,
        region: app.world.main_region,
        origin,
        goal,
        stop,
        flying,
        routed,
        plan,
        route: vec![goal],
        leg: 0,
        claimed: None,
        deadline: Instant::now() + Duration::from_secs(if routed { 20 } else { 60 }),
    });
    Ok(json!({"walk":key}))
}
pub(super) fn poll(app: &mut App, state: &Value) -> Option<Reply> {
    let Some(mut walk) = app.mcp.walk.0.take() else {
        return Some(Err(busy("Walk interrupted")));
    };
    if state["result"]["walk"] != json!(walk.key) {
        app.mcp.walk.0 = Some(walk);
        return Some(Err(busy("Walk superseded")));
    }
    let result = walk.advance(app).transpose();
    if result.is_some() {
        walk.cancel(app)
    } else {
        app.mcp.walk.0 = Some(walk)
    }
    result
}

pub(super) fn release(app: &mut App) {
    if let Some(walk) = app.mcp.walk.0.take() {
        walk.cancel(app)
    }
}

pub(super) fn tick(app: &mut App) {
    let Some(walk) = app.mcp.walk.0.as_ref() else { return };
    if !app.mcp.pending.iter().any(|p| {
        matches!(p.req.name.as_str(), "movement.walkTo" | "movement.sit")
            && p.state["result"]["walk"] == json!(walk.key)
            && !p.req.cancelled.load(Ordering::Acquire)
            && Instant::now() < p.req.deadline
    }) {
        release(app)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Room {
        door: bool,
        step: f32,
    }
    impl Surfaces for Room {
        fn ray(&self, a: Vec3, b: Vec3) -> Option<Vec3> {
            if (a.x < 1.5) == (b.x < 1.5) {
                return None;
            }
            let hit = a.lerp(b, (1.5 - a.x) / (b.x - a.x));
            (!self.door || (hit.y - 2.).abs() > 0.3).then_some(hit)
        }
        fn terrain(&self, p: Vec3) -> Option<f32> {
            Some(self.step * p.x)
        }
    }
    fn route(room: Room) -> Result<Vec<Vec3>, Error> {
        let mut plan = Plan::new(Vec3::ZERO, 4. * Vec3::X)?;
        loop {
            if let Some(path) = plan.pass(&room)? {
                return Ok(path);
            }
        }
    }
    #[test]
    fn route_through_a_door_follows_floor_height() {
        let path = route(Room { door: true, step: 0.4 }).unwrap();
        assert!(path.iter().any(|p| p.y == 2.));
        assert_eq!(path.last(), Some(&Vec3::new(4., 0., 1.6)));
    }
    #[test]
    fn no_route_does_not_fall_back_to_straight_line() {
        assert!(route(Room { door: false, step: 0. }).is_err());
        assert!(route(Room { door: true, step: 1. }).is_err());
        assert!(Plan::new(Vec3::ZERO, 45. * Vec3::X).is_err());
    }
}
