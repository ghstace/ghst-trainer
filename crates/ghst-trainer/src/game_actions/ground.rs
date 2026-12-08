//! The ground under the player and under a spawned vehicle, with VIper's engine functions ([`crate::place`] decides,
//! this reads the game and does it): teleport to the waypoint, high above it at once and onto the ground the first
//! update a downward probe finds it (the collision under it asked for every update meanwhile); a spawned vehicle
//! found in the vehicle pool the moment it is in the world and settled on its wheels, set down onto the ground if it
//! is still in the air.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use leonida_menu::classes;
use leonida_sites::engine::{self as eng, Engine};

use super::nat::{N, out_v3, v3};
use super::{Game, read_u32};
use crate::log::line as log;
use crate::mem;
use crate::place::{self, Land, Landing, ManagerRead, SpawnWatch, WaypointReads};

/// `IS_WAYPOINT_ACTIVE() -> bool` and `GET_WATER_HEIGHT(vec3, f32*) -> bool` (VIper's hash; the NativeDB calls it
/// `GET_WATER_HEIGHT_NO_WAVES`).
const IS_WAYPOINT_ACTIVE: u64 = 0x3954_A11B_DFD4_E440;
const GET_WATER_HEIGHT: u64 = 0x5D9D_3FC0_230C_96F5;
/// `GET_ENTITY_MODEL(entity) -> hash` (the hash `character_swap` uses): tells a boat or an aircraft from a car by
/// the handle alone, for the builds where the vehicle pointer never reads (Larp).
const GET_ENTITY_MODEL: u64 = 0x6DEF_2C9A_2589_560C;
/// How far above the water surface a teleported boat is put, so it settles instead of starting inside the water.
const BOAT_ABOVE_WATER: f32 = 0.5;

fn floats3(b: &[u8]) -> Option<[f32; 3]> {
    let f = |i: usize| Some(f32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?));
    Some([f(0)?, f(4)?, f(8)?])
}

/// The teleport waiting for the ground, with what it moves; the spawn waiting for its vehicle.
static LANDING: Mutex<Option<(Landing, usize)>> = Mutex::new(None);
/// The handle of the vehicle the player is in while a teleport waits: the ground steps move it too, so a player
/// who is sitting in one goes with it (the vehicle pointer is not found in every build, Larp's among them).
static LANDING_VEHICLE: Mutex<Option<[u64; 2]>> = Mutex::new(None);
static WATCH: Mutex<Option<SpawnWatch>> = Mutex::new(None);
/// Whether either waits: the game's thread then runs our work every update.
static BUSY: AtomicBool = AtomicBool::new(false);

#[repr(C, align(16))]
struct Float4([f32; 4]);

pub fn busy() -> bool {
    BUSY.load(Ordering::Relaxed)
}

fn landing() -> std::sync::MutexGuard<'static, Option<(Landing, usize)>> {
    LANDING.lock().unwrap_or_else(|e| e.into_inner())
}

fn landing_vehicle() -> std::sync::MutexGuard<'static, Option<[u64; 2]>> {
    LANDING_VEHICLE.lock().unwrap_or_else(|e| e.into_inner())
}

fn watch() -> std::sync::MutexGuard<'static, Option<SpawnWatch>> {
    WATCH.lock().unwrap_or_else(|e| e.into_inner())
}

fn refresh_busy() {
    let waits = landing().is_some() || watch().is_some();
    BUSY.store(waits, Ordering::Relaxed);
}

fn plausible(p: usize) -> bool {
    (0x1_0000..0x7FFF_FFFF_0000).contains(&p) && p & 7 == 0
}

/// What kind of vehicle the player is in. Teleport to the waypoint treats each kind differently: a boat goes to the
/// water surface at the waypoint, an aircraft keeps the height it flies at, a land vehicle lands on the ground, and
/// a train is refused.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Ride {
    None,
    Land,
    Boat,
    Aircraft,
    Train,
}

/// The kind of a vehicle from its model key, by the same [`classes`] lists the menu's vehicle pages use.
pub(super) fn ride_of_key(key: u64) -> Ride {
    let named = |list: &[&str]| classes::key_in(list, &super::model_key, key);
    if named(&classes::BOATS) {
        Ride::Boat
    } else if named(&classes::AIRCRAFT) {
        Ride::Aircraft
    } else if named(&classes::TRAINS) {
        Ride::Train
    } else {
        Ride::Land
    }
}

impl Game {
    /// An entity's place in the world, from its packed position.
    pub(super) fn position_of(&self, ent: usize) -> Option<[f32; 3]> {
        let b: [u8; 16] = mem::read_vec(ent + eng::ENTITY_POSITION, 16)?
            .try_into()
            .ok()?;
        let p = place::unpack(&b, eng::POSITION_CELL);
        p.iter()
            .all(|c| c.is_finite() && c.abs() < 1.0e6)
            .then_some(p)
    }

    /// The map waypoint's (x, y) and which read gave it ([`place::choose_waypoint`]): VIper's waypoint manager, the
    /// map's waypoint place (VIper's build only) and `IS_WAYPOINT_ACTIVE`, every value read written to the log.
    ///
    /// # Safety
    /// On the game's thread, from the deferred call.
    pub(super) unsafe fn waypoint(&self) -> Result<([f32; 2], &'static str), String> {
        let global = self.eng(Engine::WaypointMgr).ok();
        let manager = global.map(|g| {
            let at = mem::read_u64(g).unwrap_or(0) as usize;
            if at == 0 {
                return ManagerRead {
                    at,
                    blip: 0,
                    set: 0,
                    x: None,
                    y: None,
                };
            }
            ManagerRead {
                at,
                blip: mem::read_u64(at + eng::waypoint::BLIP).unwrap_or(0),
                set: mem::read_vec(at + eng::waypoint::SET_FLAG, 1).map_or(0, |b| b[0]),
                x: read_u32(at + eng::waypoint::X).map(f32::from_bits),
                y: read_u32(at + eng::waypoint::Y).map(f32::from_bits),
            }
        });
        let map = if self.vipers_build {
            mem::read_vec(self.base + eng::waypoint::MAP_PLACE_RVA, 12).and_then(|b| floats3(&b))
        } else {
            None
        };
        // SAFETY: forwarded from this function's contract; IS_WAYPOINT_ACTIVE takes nothing and gives a bool.
        let active = unsafe { self.native(IS_WAYPOINT_ACTIVE, &[]) }
            .ok()
            .map(|r| r[0] & 0xFF != 0);
        let reads = WaypointReads {
            manager,
            map,
            active,
        };
        let dump = manager
            .filter(|m| m.at != 0)
            .and_then(|m| mem::read_vec(m.at, 0x40))
            .map_or_else(
                || "unreadable".to_owned(),
                |b| {
                    b.as_chunks::<8>()
                        .0
                        .iter()
                        .map(|q| format!("{:016x}", u64::from_le_bytes(*q)))
                        .collect::<Vec<_>>()
                        .join(" ")
                },
            );
        let chosen = place::choose_waypoint(&reads);
        log(&format!(
            "teleport: waypoint reads: VIper's manager (global {}) {}; its first 0x40 bytes {dump}; the map's waypoint place (+{:#x}) {}; IS_WAYPOINT_ACTIVE {}; taken: {}",
            global.map_or("not found".to_owned(), |g| format!("+{:#x}", g - self.base)),
            manager.map_or("not read".to_owned(), |m| format!(
                "at {:#x}: blip {:#x}, set flag {}, x {:?}, y {:?}",
                m.at, m.blip, m.set, m.x, m.y
            )),
            eng::waypoint::MAP_PLACE_RVA,
            if self.vipers_build {
                map.map_or("unreadable".to_owned(), |p| {
                    format!("x {}, y {}, ground z {}", p[0], p[1], p[2])
                })
            } else {
                "not read (not VIper's build)".to_owned()
            },
            active.map_or("not called (native not found)".to_owned(), |a| a
                .to_string()),
            match &chosen {
                Ok(([x, y], from)) => format!("({x:.1}, {y:.1}) from {from}"),
                Err(why) => format!("none: {why}"),
            }
        ));
        chosen
    }

    /// Open water ([`place::open_water`]): its surface (x, y, height). Around `at` for a boat
    /// ([`place::water_probes`], nearest first, `None` when there is none within [`place::WATER_NEAR`]), or right
    /// at `at` with `only_here` (whether the player is on the water).
    ///
    /// # Safety
    /// On the game's thread, from the deferred call.
    pub(super) unsafe fn water_near(
        &self,
        at: [f32; 3],
        only_here: bool,
    ) -> Result<Option<[f32; 3]>, String> {
        let probes = if only_here {
            vec![[at[0], at[1]]]
        } else {
            place::water_probes(at)
        };
        for [x, y] in probes {
            let mut h = Float4([f32::NAN; 4]);
            let args = [
                u64::from(x.to_bits()) | (u64::from(y.to_bits()) << 32),
                u64::from(at[2].to_bits()),
                &raw mut h as usize as u64,
            ];
            // SAFETY: forwarded; GET_WATER_HEIGHT as VIper calls it: a vec3 in two slots and an aligned float out.
            let found = unsafe { self.native(GET_WATER_HEIGHT, &args) }?[0] & 0xFF != 0;
            let water = found.then_some(h.0[0]);
            // SAFETY: forwarded; the probe down from above the water.
            let ground =
                water.and_then(|w| unsafe { self.ground_z([x, y, w + place::PROBE_ABOVE]) });
            if let Some(w) = place::open_water(water, ground) {
                return Ok(Some([x, y, w]));
            }
        }
        Ok(None)
    }

    /// The terrain height map's height at (x, y), if it is loaded there.
    ///
    /// # Safety
    /// On the game's thread, from the deferred call.
    pub(super) unsafe fn terrain(&self, x: f32, y: f32) -> Option<f32> {
        let at = self.eng(Engine::HeightmapHeight).ok()?;
        // SAFETY: the game's function at a site checked by its bytes: two floats in, one out.
        let height = unsafe {
            std::mem::transmute::<usize, unsafe extern "win64" fn(f32, f32) -> f32>(at)(x, y)
        };
        place::terrain(height)
    }

    /// The ground below `from`, where its collision is loaded.
    ///
    /// # Safety
    /// On the game's thread, from the deferred call.
    pub(super) unsafe fn ground_z(&self, from: [f32; 3]) -> Option<f32> {
        let at = self.eng(Engine::GroundZ).ok()?;
        let pos = Float4([from[0], from[1], from[2], 0.0]);
        let mut z = 0.0f32;
        let mut normal = Float4([0.0; 4]);
        // SAFETY: the game's probe at a site checked by its bytes, with VIper's arguments: an aligned position in,
        // a height and an aligned normal out.
        let found = unsafe {
            std::mem::transmute::<
                usize,
                unsafe extern "win64" fn(*const Float4, *mut f32, *mut Float4) -> bool,
            >(at)(&pos, &mut z, &mut normal)
        };
        (found && z.is_finite()).then_some(z)
    }

    /// Asks the collision streaming for the collision at `at` (one-shot: asked again every update while waiting).
    ///
    /// # Safety
    /// On the game's thread, from the deferred call.
    unsafe fn request_collision(&self, at: [f32; 3]) {
        if let Ok(f) = self.eng(Engine::CollisionRequestAt) {
            let p = Float4([at[0], at[1], at[2], 0.0]);
            // SAFETY: the game's request at a site checked by its bytes, with an aligned position.
            unsafe { std::mem::transmute::<usize, unsafe extern "win64" fn(*const Float4)>(f)(&p) };
        }
    }

    /// Moves `ent` through its own position setter, when that is the entities' or the vehicles' one VIper knows.
    ///
    /// # Safety
    /// On the game's thread, from the deferred call; `ent` a live entity.
    pub(super) unsafe fn set_position(&self, ent: usize, at: [f32; 3], warp: bool) -> Result<(), String> {
        let slot = mem::read_u64(ent)
            .and_then(|vt| mem::read_u64(vt as usize + eng::VT_SET_POSITION))
            .ok_or("its position setter does not read")? as usize;
        let known =
            [Engine::EntitySetPosition, Engine::VehicleSetPosition].map(|e| self.eng(e).ok());
        if !known.contains(&Some(slot)) {
            return Err(format!(
                "its position setter (+{:#x}) is not one VIper knows",
                slot.wrapping_sub(self.base)
            ));
        }
        let v = Float4([at[0], at[1], at[2], 0.0]);
        // SAFETY: the entity's own setter, checked above against VIper's sites: (entity, position, update the world,
        // update the physics, warp).
        unsafe {
            std::mem::transmute::<usize, unsafe extern "win64" fn(usize, *const Float4, u8, u8, u8)>(
                slot,
            )(ent, &v, 1, 1, u8::from(warp));
        }
        Ok(())
    }

    /// The game's own settling of a vehicle on its wheels on the ground.
    ///
    /// # Safety
    /// On the game's thread, from the deferred call; `veh` a live vehicle.
    pub(super) unsafe fn place_on_ground(&self, veh: usize) -> Result<(), String> {
        let f = self.eng(Engine::VehiclePlaceOnGround)?;
        // SAFETY: the game's function at a site checked by its bytes; it takes the vehicle.
        unsafe { std::mem::transmute::<usize, unsafe extern "win64" fn(usize)>(f)(veh) };
        Ok(())
    }

    /// What kind of vehicle a vehicle entity is, from its archetype's model hash (a land vehicle when that does not
    /// read: the ground landing is the safe default).
    fn ride_of(&self, ent: usize) -> Ride {
        let key = mem::read_u64(ent + eng::ENTITY_ARCHETYPE)
            .filter(|arch| *arch != 0)
            .and_then(|arch| mem::read_u64(arch as usize + eng::ARCHETYPE_MODEL_HASH));
        key.map_or(Ride::Land, ride_of_key)
    }

    /// The same from a handle, through `GET_ENTITY_MODEL`.
    ///
    /// # Safety
    /// On the game's thread, from the deferred call; `h` a live entity's handle.
    unsafe fn ride_of_handle(&self, h: [u64; 2]) -> Ride {
        // SAFETY: forwarded; GET_ENTITY_MODEL (entity) -> hash.
        let key = unsafe { self.native(GET_ENTITY_MODEL, &[h[0], h[1]]) }.map_or(0, |r| r[0]);
        if key == 0 {
            Ride::Land
        } else {
            ride_of_key(key)
        }
    }

    /// The handle of the vehicle the player is in, or `None` on foot: the vehicle entity's reference from
    /// [`Self::my_vehicle_ptr`] when that path reads, and `GET_VEHICLE_PED_IS_USING` when it does not (Larp: the
    /// ped's vehicle info is not readable there).
    ///
    /// # Safety
    /// On the game's thread, from the deferred call.
    unsafe fn vehicle_handle(&self) -> Option<[u64; 2]> {
        // SAFETY: forwarded from this function's contract.
        if let Ok(v) = unsafe { self.my_vehicle_ptr() } {
            if let Ok(h) = self.script_ref(v) {
                return Some(h);
            }
        }
        // SAFETY: as above; PLAYER_PED_ID takes no arguments and GET_VEHICLE_PED_IS_USING takes (ped, false).
        let me = unsafe { self.call(N::PLAYER_PED_ID, &[]) }.ok()?;
        if me[0] == 0 && me[1] == 0 {
            return None;
        }
        // SAFETY: as above.
        let v = unsafe { self.call(N::GET_VEHICLE_PED_IS_USING, &[me[0], me[1], 0]) }.ok()?;
        ([v[0], v[1]] != [0, 0]).then_some([v[0], v[1]])
    }

    /// An entity handle's place in the world, through `GET_ENTITY_COORDS`.
    ///
    /// # Safety
    /// On the game's thread, from the deferred call; `h` a live entity's handle.
    unsafe fn handle_coords(&self, h: [u64; 2]) -> Option<[f32; 3]> {
        // SAFETY: forwarded; GET_ENTITY_COORDS (entity, false).
        let r = unsafe { self.call(N::GET_ENTITY_COORDS, &[h[0], h[1], 0]) }.ok()?;
        let p = out_v3(&r);
        p.iter()
            .all(|c| c.is_finite() && c.abs() < 1.0e6)
            .then_some(p)
    }

    /// Moves an entity by its handle, through `SET_ENTITY_COORDS` as GHST's own teleport calls it: nine slots with
    /// the three axis flags off, so the entity keeps its rotation.
    ///
    /// # Safety
    /// On the game's thread, from the deferred call; `h` a live entity's handle.
    unsafe fn warp_handle(&self, h: [u64; 2], at: [f32; 3]) -> Result<(), String> {
        let s = v3(at);
        // SAFETY: forwarded; SET_ENTITY_COORDS with its nine slots.
        unsafe {
            self.call(
                N::SET_ENTITY_COORDS,
                &[h[0], h[1], s[0], s[1], 0, 0, 0, 1, 0],
            )
        }
        .map(|_| ())
    }

    /// Teleport to the map waypoint: the player's vehicle if they are in one (with whoever is in it), else the
    /// player, high above the waypoint now and onto the ground once it has loaded ([`Self::keep_landing`]).
    ///
    /// # Safety
    /// On the game's thread, from the deferred call.
    pub(super) unsafe fn teleport_to_waypoint(&self, frame: u64) -> Result<String, String> {
        // SAFETY: forwarded from this function's contract.
        let ([x, y], from) = unsafe { self.waypoint() }?;
        // SAFETY: forwarded from this function's contract.
        let terrain = unsafe { self.terrain(x, y) };
        let high = place::waiting_height(terrain);
        // SAFETY: as above.
        let pointer = unsafe { self.my_vehicle_ptr() }.ok();
        let handle = unsafe { self.vehicle_handle() };
        let ride = match (pointer, handle) {
            (Some(v), _) => self.ride_of(v),
            (None, Some(h)) => unsafe { self.ride_of_handle(h) },
            (None, None) => Ride::None,
        };
        log(&format!(
            "teleport: vehicle pointer {pointer:x?}, handle {handle:x?}, kind {ride:?}; waypoint ({x:.1}, {y:.1}) from {from}"
        ));
        match ride {
            Ride::Train => Err(
                "teleport: not done: you are in a train, and trains stay on their tracks".into(),
            ),
            Ride::Boat => {
                // SAFETY: forwarded; the water right at the waypoint (only_here).
                let water = unsafe { self.water_near([x, y, high], true) }?;
                let Some([wx, wy, wz]) = water else {
                    return Err(format!(
                        "teleport: not done: no open water at the waypoint ({x:.1}, {y:.1}); a boat is not put on land"
                    ));
                };
                let at = [wx, wy, wz + BOAT_ABOVE_WATER];
                if let Some(v) = pointer {
                    unsafe { self.set_position(v, at, true) }
                        .map_err(|why| format!("teleport: your boat could not be moved: {why}"))?;
                }
                if let Some(h) = handle {
                    unsafe { self.warp_handle(h, at) }
                        .map_err(|why| format!("teleport: your boat could not be moved: {why}"))?;
                }
                let line = format!(
                    "teleport: your boat to the water at the waypoint ({wx:.1}, {wy:.1}, surface {wz:.1}, put at {:.1}); a boat is not set on the ground",
                    at[2]
                );
                log(&line);
                Ok(line)
            }
            Ride::Aircraft => {
                let now = match pointer {
                    Some(v) => self.position_of(v),
                    None => match handle {
                        Some(h) => unsafe { self.handle_coords(h) },
                        None => None,
                    },
                };
                let Some(now) = now else {
                    return Err("teleport: not done: the aircraft's place does not read".into());
                };
                // SAFETY: forwarded; the ground under where the aircraft flies now.
                let was = unsafe { self.terrain(now[0], now[1]) };
                let flown = match (was, terrain) {
                    (Some(was), Some(_)) => (now[2] - was).max(1.0),
                    _ => high - terrain.unwrap_or(0.0),
                };
                let z = terrain.map_or(now[2], |h| h + flown);
                let at = [x, y, z];
                if let Some(v) = pointer {
                    unsafe { self.set_position(v, at, true) }
                        .map_err(|why| format!("teleport: your aircraft could not be moved: {why}"))?;
                }
                if let Some(h) = handle {
                    unsafe { self.warp_handle(h, at) }
                        .map_err(|why| format!("teleport: your aircraft could not be moved: {why}"))?;
                }
                let line = format!(
                    "teleport: your aircraft to ({x:.1}, {y:.1}) keeping {flown:.1} m above the ground (at {z:.1}); an aircraft is not set on the ground, throttle up to fly on"
                );
                log(&line);
                Ok(line)
            }
            Ride::None | Ride::Land => {
                let target = match pointer {
                    Some(v) => v,
                    None => self.ped().ok_or("there is no player")?,
                };
                *landing_vehicle() = handle;
                if let Some(h) = handle {
                    if let Err(why) = unsafe { self.warp_handle(h, [x, y, high]) } {
                        log(&format!("teleport: the vehicle warp not done: {why}"));
                    }
                }
                // SAFETY: as above; the player or the vehicle they are in, live this update.
                unsafe { self.set_position(target, [x, y, high], true) }
                    .map_err(|why| format!("teleport: the player could not be moved: {why}"))?;
                *landing() = Some((
                    Landing {
                        x,
                        y,
                        high,
                        since: frame,
                        vehicle: pointer.is_some(),
                    },
                    target,
                ));
                refresh_busy();
                Ok(format!(
                    "teleport: the {} to the waypoint ({x:.1}, {y:.1}, from {from}); terrain height {}; waiting at height {high:.1} for the ground to load",
                    if pointer.is_some() { "vehicle" } else { "player" },
                    terrain.map_or("not loaded".to_owned(), |h| format!("{h:.1}"))
                ))
            }
        }
    }

    /// A waiting teleport's step this update.
    ///
    /// # Safety
    /// On the game's thread, from the deferred call.
    pub(super) unsafe fn keep_landing(&self, frame: u64) {
        let Some((l, target)) = *landing() else {
            return;
        };
        // The vehicle's handle, moved alongside the pointer's target when the pointer path found no vehicle.
        let held = *landing_vehicle();
        let warped = held.filter(|_| !l.vehicle);
        // SAFETY: forwarded from this function's contract.
        let now = if l.vehicle {
            unsafe { self.my_vehicle_ptr() }.ok()
        } else {
            self.ped()
        };
        if now != Some(target) && held.is_none() {
            log(&format!(
                "update {frame}: teleport stopped: the {} changed while waiting for the ground",
                if l.vehicle { "vehicle" } else { "player" }
            ));
            *landing() = None;
            *landing_vehicle() = None;
            refresh_busy();
            return;
        }
        // SAFETY: forwarded; the target is the live player or their vehicle (checked above).
        unsafe {
            self.request_collision([l.x, l.y, l.high]);
            match l.step(
                frame,
                self.ground_z([l.x, l.y, l.high + place::PROBE_ABOVE]),
            ) {
                Land::Hold => {
                    let _ = self.set_position(target, [l.x, l.y, l.high], true);
                    if let Some(h) = warped {
                        let _ = self.warp_handle(h, [l.x, l.y, l.high]);
                    }
                    return;
                }
                Land::At(z) => {
                    let set = self.set_position(target, [l.x, l.y, z], true);
                    if l.vehicle && set.is_ok() {
                        let _ = self.place_on_ground(target);
                    }
                    if let Some(h) = warped {
                        if let Err(why) = self.warp_handle(h, [l.x, l.y, z]) {
                            log(&format!(
                                "update {frame}: teleport: the vehicle warp not done: {why}"
                            ));
                        }
                    }
                    // SAFETY: forwarded; where the thing we moved reads, a frame later.
                    let landed = self.position_of(target);
                    log(&format!(
                        "update {frame}: teleport: on the ground at ({:.1}, {:.1}, {z:.1}) after {} updates{}; the target now at {landed:?}",
                        l.x,
                        l.y,
                        frame - l.since,
                        set.err()
                            .map_or(String::new(), |why| format!(" (not set: {why})"))
                    ));
                }
                Land::GiveUp => match self.terrain(l.x, l.y) {
                    Some(h) => {
                        let z = h + place::PED_ABOVE_GROUND;
                        let _ = self.set_position(target, [l.x, l.y, z], true);
                        if let Some(handle) = warped {
                            let _ = self.warp_handle(handle, [l.x, l.y, z]);
                        }
                        log(&format!(
                            "update {frame}: teleport: the collision under the waypoint did not load in {} updates; set on the terrain height map at {z:.1}",
                            place::LAND_WAIT
                        ));
                    }
                    None => log(&format!(
                        "update {frame}: teleport: neither the collision nor the terrain under the waypoint loaded in {} updates; left at height {:.1}",
                        place::LAND_WAIT,
                        l.high
                    )),
                },
            }
        }
        *landing() = None;
        *landing_vehicle() = None;
        refresh_busy();
    }

    /// The vehicles of model `key` in the vehicle pool: address, place and whether it is in the world yet.
    pub(super) fn vehicles_of(&self, key: u64) -> Result<Vec<(usize, [f32; 3], bool)>, String> {
        let pool = mem::read_u64(self.eng(Engine::VehiclePool)?).unwrap_or(0) as usize;
        if !plausible(pool) {
            return Err("the vehicle pool is not there".into());
        }
        let storage = mem::read_u64(pool + eng::pool::STORAGE).unwrap_or(0) as usize;
        let stride = read_u32(pool + eng::pool::STRIDE).unwrap_or(0) as usize;
        let cap = (read_u32(pool + eng::pool::CAPACITY).unwrap_or(0) as usize).min(1 << 14);
        let flags = mem::read_u64(pool + eng::pool::FLAGS).unwrap_or(0) as usize;
        let mask = read_u32(pool + eng::pool::LIVE_MASK).unwrap_or(0);
        if !plausible(storage) || stride == 0 || !plausible(flags) {
            return Err("the vehicle pool does not read".into());
        }
        let flags = mem::read_vec(flags, 4 * cap).ok_or("the vehicle pool's slots do not read")?;
        Ok(flags
            .as_chunks::<4>()
            .0
            .iter()
            .enumerate()
            .filter(|(_, f)| mask & !u32::from_le_bytes(**f) == 0)
            .map(|(i, _)| storage + stride * i)
            .filter(|&v| {
                let arch = mem::read_u64(v + eng::ENTITY_ARCHETYPE).unwrap_or(0) as usize;
                arch != 0 && mem::read_u64(arch + eng::ARCHETYPE_MODEL_HASH) == Some(key)
            })
            .filter_map(|v| {
                let in_world =
                    read_u32(v + eng::ENTITY_WORLD_SLOT).is_some_and(|s| s & 0xFFFE != 0x7FFE);
                Some((v, self.position_of(v)?, in_world))
            })
            .collect())
    }

    /// Before the game's vehicle spawn: notes the vehicles of that model already there, so the new one is found and
    /// set on the ground ([`Self::keep_spawn`]). Why not, if it can't be.
    pub(super) fn watch_spawn(
        &self,
        key: u64,
        frame: u64,
        water: Option<[f32; 3]>,
    ) -> Result<(), String> {
        if let Some(site) = self
            .engine
            .first_missing(&[Engine::VehiclePool, Engine::VehiclePlaceOnGround])
        {
            return Err(format!("VIper's engine site {site} was not found"));
        }
        let before = self
            .vehicles_of(key)?
            .into_iter()
            .map(|(v, _, _)| v)
            .collect();
        *watch() = Some(SpawnWatch {
            key,
            before,
            since: frame,
            water,
        });
        refresh_busy();
        Ok(())
    }

    /// A spawn's step this update: its vehicle, once it is in the world near the player, on the ground.
    ///
    /// # Safety
    /// On the game's thread, from the deferred call.
    pub(super) unsafe fn keep_spawn(&self, frame: u64) {
        let Some(w) = watch().clone() else { return };
        let me = self.ped().and_then(|p| self.position_of(p));
        let picked = match (self.vehicles_of(w.key), me) {
            (Ok(seen), Some(me)) => w.pick(&seen, me).map(|v| (v, me)),
            (Err(why), _) => {
                log(&format!(
                    "update {frame}: spawn: not put on the ground: {why}"
                ));
                *watch() = None;
                refresh_busy();
                return;
            }
            (_, None) => None,
        };
        let Some((veh, me)) = picked else {
            if w.expired(frame) {
                log(&format!(
                    "update {frame}: spawn: the vehicle did not show up near you in {} updates; not put on the ground",
                    place::SPAWN_WAIT
                ));
                *watch() = None;
                refresh_busy();
            }
            return;
        };
        *watch() = None;
        refresh_busy();
        let first = self.position_of(veh);
        if let Some([x, y, h]) = w.water {
            let on = [x, y, h + place::BOAT_ABOVE_WATER];
            // SAFETY: forwarded; `veh` is a live vehicle the pool holds this update.
            let set = unsafe { self.set_position(veh, on, true) };
            log(&format!(
                "update {frame}: spawn: boat {:#018x} found after {} updates at {:?}; {}",
                w.key,
                frame - w.since,
                first,
                match set {
                    Ok(()) => format!("set on the water at ({x:.1}, {y:.1}, {:.1})", on[2]),
                    Err(why) => format!("not moved to the water: {why}"),
                }
            ));
            // SAFETY: forwarded; on the game's thread.
            unsafe { self.clean_spawned(self.position_of(veh), frame) };
            return;
        }
        // SAFETY: forwarded; `veh` is a live vehicle the pool holds this update.
        unsafe {
            let _ = self.place_on_ground(veh);
            let Some(at) = self.position_of(veh) else {
                return;
            };
            let (ground, from) = place::ground_for_spawn(
                self.ground_z([at[0], at[1], at[2] + 2.0]),
                self.terrain(at[0], at[1]),
                me[2],
            );
            let mut line = format!(
                "update {frame}: spawn: vehicle {:#018x} put on its wheels after {} updates, at height {:.1} (was {:.1}); ground {ground:.1} from {from}",
                w.key,
                frame - w.since,
                at[2],
                first.map_or(f32::NAN, |p| p[2])
            );
            if at[2] - ground > place::STILL_IN_THE_AIR {
                let down = [at[0], at[1], ground + place::VEHICLE_ABOVE_GROUND];
                match self.set_position(veh, down, true) {
                    Ok(()) => {
                        let _ = self.place_on_ground(veh);
                        line += &format!(
                            "; it was still in the air, so it was set down at {:.1}",
                            down[2]
                        );
                    }
                    Err(why) => line += &format!("; still in the air, not set down: {why}"),
                }
            }
            log(&line);
            self.clean_spawned(self.position_of(veh), frame);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(name: &str) -> u64 {
        super::super::model_key(name)
    }

    #[test]
    fn a_boat_an_aircraft_a_train_and_a_car_are_told_apart_by_the_model_key() {
        assert_eq!(ride_of_key(key("dinghy")), Ride::Boat);
        assert_eq!(ride_of_key(key("shamal")), Ride::Aircraft);
        assert_eq!(ride_of_key(key("freight")), Ride::Train);
        assert_eq!(ride_of_key(key("sanchez")), Ride::Land);
    }

    #[test]
    fn the_boat_sits_a_little_above_the_surface_it_lands_on() {
        assert_eq!(BOAT_ABOVE_WATER, 0.5);
    }
}
