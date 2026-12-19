//! Paths, actions and interaction profiles.
//!
//! The headset's controllers are Oculus Touch controllers, so that is the profile apps
//! get when they suggest bindings for it; apps that only know the Khronos simple
//! controller get that instead.

use crate::api::{self, Event, SessionInner};
use crate::math::Pose;
use crate::{enumerate, guard, read_str, Registry};
use astravr_xrproto as proto;
use openxr_sys as xr;
use std::collections::HashMap;
use std::ffi::{c_char, CStr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

pub static ACTION_SETS: Registry<ActionSet> = Registry::new();
pub static ACTIONS: Registry<Action> = Registry::new();

const TOUCH: &str = "/interaction_profiles/oculus/touch_controller";
const SIMPLE: &str = "/interaction_profiles/khr/simple_controller";
const HANDS: [&str; 2] = ["/user/hand/left", "/user/hand/right"];

macro_rules! tri {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(r) => return r,
        }
    };
}

// ---------------------------------------------------------------- paths

#[derive(Default)]
pub struct Paths {
    inner: Mutex<(Vec<String>, HashMap<String, u64>)>,
}

impl Paths {
    pub fn intern(&self, s: &str) -> u64 {
        let mut g = self.inner.lock().unwrap();
        if let Some(&id) = g.1.get(s) {
            return id;
        }
        g.0.push(s.to_owned());
        let id = g.0.len() as u64;
        g.1.insert(s.to_owned(), id);
        id
    }

    pub fn name(&self, id: u64) -> Option<String> {
        let g = self.inner.lock().unwrap();
        (id >= 1).then(|| g.0.get(id as usize - 1).cloned()).flatten()
    }
}

/// OpenXR's well-formed path rules: `/`-separated components of `[a-z0-9-_.]`, none empty
/// or made only of dots, no trailing slash.
fn well_formed(s: &str) -> bool {
    if !s.starts_with('/') || s.len() < 2 || s.ends_with('/') {
        return false;
    }
    s[1..].split('/').all(|c| {
        !c.is_empty()
            && !c.chars().all(|ch| ch == '.')
            && c.chars().all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '-' | '_' | '.'))
    })
}

fn hand_of(path: &str) -> Option<usize> {
    HANDS.iter().position(|h| *h == path)
}

pub unsafe extern "system" fn string_to_path(h: xr::Instance, s: *const c_char, out: *mut xr::Path) -> xr::Result {
    let Some(inst) = api::INSTANCES.get(h.into_raw()) else { return xr::Result::ERROR_HANDLE_INVALID };
    if s.is_null() || out.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    let s = CStr::from_ptr(s).to_string_lossy();
    if !well_formed(&s) {
        return xr::Result::ERROR_PATH_FORMAT_INVALID;
    }
    *out = xr::Path::from_raw(inst.paths.intern(&s));
    xr::Result::SUCCESS
}

pub unsafe extern "system" fn path_to_string(
    h: xr::Instance,
    path: xr::Path,
    capacity: u32,
    count: *mut u32,
    buffer: *mut c_char,
) -> xr::Result {
    let Some(inst) = api::INSTANCES.get(h.into_raw()) else { return xr::Result::ERROR_HANDLE_INVALID };
    let Some(name) = inst.paths.name(path.into_raw()) else { return xr::Result::ERROR_PATH_INVALID };
    let bytes: Vec<c_char> = name.bytes().map(|b| b as c_char).chain(std::iter::once(0)).collect();
    enumerate(capacity, count, buffer, bytes.len(), |i, c| *c = bytes[i])
}

// ---------------------------------------------------------------- actions

pub struct ActionSet {
    pub handle: u64,
    pub instance: u64,
    pub name: String,
    pub actions: Mutex<Vec<Arc<Action>>>,
    pub attached: AtomicBool,
}

pub struct Action {
    pub handle: u64,
    pub set: u64,
    pub instance: u64,
    pub name: String,
    pub ty: xr::ActionType,
    pub subactions: Vec<u64>,
}

pub fn action(h: xr::Action) -> Result<Arc<Action>, xr::Result> {
    ACTIONS.get(h.into_raw()).ok_or(xr::Result::ERROR_HANDLE_INVALID)
}

pub fn forget_instance(instance: u64) {
    ACTIONS.remove_where(|a| a.instance == instance);
    ACTION_SETS.remove_where(|s| s.instance == instance);
}

/// Action and action set names: lowercase letters, digits, `-`, `_`, `.`.
fn valid_name(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | '.'))
}

pub unsafe extern "system" fn create_action_set(h: xr::Instance, info: *const xr::ActionSetCreateInfo, out: *mut xr::ActionSet) -> xr::Result {
    guard("xrCreateActionSet", || {
        let Some(inst) = api::INSTANCES.get(h.into_raw()) else { return xr::Result::ERROR_HANDLE_INVALID };
        if info.is_null() || out.is_null() || (*info).ty != xr::StructureType::ACTION_SET_CREATE_INFO {
            return xr::Result::ERROR_VALIDATION_FAILURE;
        }
        let name = read_str(&(*info).action_set_name);
        if !valid_name(&name) {
            return xr::Result::ERROR_PATH_FORMAT_INVALID;
        }
        let taken = ACTION_SETS.any(|s| s.instance == inst.handle && s.name == name);
        if taken {
            return xr::Result::ERROR_NAME_DUPLICATED;
        }
        let (sh, _) = ACTION_SETS.insert(|handle| ActionSet {
            handle,
            instance: inst.handle,
            name,
            actions: Mutex::new(Vec::new()),
            attached: AtomicBool::new(false),
        });
        *out = xr::ActionSet::from_raw(sh);
        xr::Result::SUCCESS
    })
}

pub unsafe extern "system" fn destroy_action_set(h: xr::ActionSet) -> xr::Result {
    match ACTION_SETS.remove(h.into_raw()) {
        Some(set) => {
            ACTIONS.remove_where(|a| a.set == set.handle);
            xr::Result::SUCCESS
        }
        None => xr::Result::ERROR_HANDLE_INVALID,
    }
}

pub unsafe extern "system" fn create_action(h: xr::ActionSet, info: *const xr::ActionCreateInfo, out: *mut xr::Action) -> xr::Result {
    guard("xrCreateAction", || {
        let Some(set) = ACTION_SETS.get(h.into_raw()) else { return xr::Result::ERROR_HANDLE_INVALID };
        if info.is_null() || out.is_null() || (*info).ty != xr::StructureType::ACTION_CREATE_INFO {
            return xr::Result::ERROR_VALIDATION_FAILURE;
        }
        if set.attached.load(Ordering::Relaxed) {
            return xr::Result::ERROR_ACTIONSETS_ALREADY_ATTACHED;
        }
        let Some(inst) = api::INSTANCES.get(set.instance) else { return xr::Result::ERROR_HANDLE_INVALID };
        let i = &*info;
        let name = read_str(&i.action_name);
        if !valid_name(&name) {
            return xr::Result::ERROR_PATH_FORMAT_INVALID;
        }
        if set.actions.lock().unwrap().iter().any(|a| a.name == name) {
            return xr::Result::ERROR_NAME_DUPLICATED;
        }
        let mut subactions = Vec::new();
        for k in 0..i.count_subaction_paths as usize {
            let p = (*i.subaction_paths.add(k)).into_raw();
            let Some(pname) = inst.paths.name(p) else { return xr::Result::ERROR_PATH_INVALID };
            let known = HANDS.contains(&pname.as_str()) || pname == "/user/head" || pname == "/user/gamepad";
            if !known || subactions.contains(&p) {
                return xr::Result::ERROR_PATH_UNSUPPORTED;
            }
            subactions.push(p);
        }
        let ty = i.action_type;
        let (ah, a) = ACTIONS.insert(|handle| Action { handle, set: set.handle, instance: set.instance, name, ty, subactions });
        set.actions.lock().unwrap().push(a);
        *out = xr::Action::from_raw(ah);
        xr::Result::SUCCESS
    })
}

pub unsafe extern "system" fn destroy_action(h: xr::Action) -> xr::Result {
    match ACTIONS.remove(h.into_raw()) {
        Some(a) => {
            if let Some(set) = ACTION_SETS.get(a.set) {
                set.actions.lock().unwrap().retain(|x| x.handle != a.handle);
            }
            xr::Result::SUCCESS
        }
        None => xr::Result::ERROR_HANDLE_INVALID,
    }
}

// ---------------------------------------------------------------- bindings

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Input {
    Trigger,
    TriggerTouch,
    Squeeze,
    Stick,
    StickX,
    StickY,
    StickClick,
    StickTouch,
    ThumbrestTouch,
    Primary,
    PrimaryTouch,
    Secondary,
    SecondaryTouch,
    Menu,
    System,
    Grip,
    Aim,
    Haptic,
}

/// A binding path of a profile, as (hand, input). Parent paths (`.../trigger`) stand for
/// their main component, as the spec allows.
fn parse_binding(profile: &str, path: &str) -> Option<(usize, Input)> {
    let (hand, rest) = HANDS.iter().enumerate().find_map(|(i, h)| path.strip_prefix(h).map(|r| (i, r)))?;
    use Input::*;
    let common = match rest {
        "/input/grip/pose" | "/input/grip" => Some(Grip),
        "/input/aim/pose" | "/input/aim" => Some(Aim),
        "/output/haptic" => Some(Haptic),
        _ => None,
    };
    if common.is_some() {
        return common.map(|i| (hand, i));
    }
    let input = if profile == TOUCH {
        let (primary, secondary) = if hand == 0 { ("x", "y") } else { ("a", "b") };
        match rest {
            "/input/trigger/value" | "/input/trigger" => Trigger,
            "/input/trigger/touch" => TriggerTouch,
            "/input/squeeze/value" | "/input/squeeze" => Squeeze,
            "/input/thumbstick" => Stick,
            "/input/thumbstick/x" => StickX,
            "/input/thumbstick/y" => StickY,
            "/input/thumbstick/click" => StickClick,
            "/input/thumbstick/touch" => StickTouch,
            "/input/thumbrest/touch" | "/input/thumbrest" => ThumbrestTouch,
            "/input/menu/click" | "/input/menu" if hand == 0 => Menu,
            "/input/system/click" | "/input/system" if hand == 1 => System,
            r => {
                let c = r.strip_prefix("/input/")?;
                if c == format!("{primary}/click") || c == primary {
                    Primary
                } else if c == format!("{primary}/touch") {
                    PrimaryTouch
                } else if c == format!("{secondary}/click") || c == secondary {
                    Secondary
                } else if c == format!("{secondary}/touch") {
                    SecondaryTouch
                } else {
                    return None;
                }
            }
        }
    } else if profile == SIMPLE {
        match rest {
            "/input/select/click" | "/input/select" => Trigger,
            "/input/menu/click" | "/input/menu" => {
                if hand == 0 {
                    Menu
                } else {
                    System
                }
            }
            _ => return None,
        }
    } else {
        return None;
    };
    Some((hand, input))
}

pub unsafe extern "system" fn suggest_interaction_profile_bindings(
    h: xr::Instance,
    info: *const xr::InteractionProfileSuggestedBinding,
) -> xr::Result {
    guard("xrSuggestInteractionProfileBindings", || {
        let Some(inst) = api::INSTANCES.get(h.into_raw()) else { return xr::Result::ERROR_HANDLE_INVALID };
        if info.is_null() || (*info).ty != xr::StructureType::INTERACTION_PROFILE_SUGGESTED_BINDING {
            return xr::Result::ERROR_VALIDATION_FAILURE;
        }
        let i = &*info;
        let profile_id = i.interaction_profile.into_raw();
        let Some(profile) = inst.paths.name(profile_id) else { return xr::Result::ERROR_PATH_INVALID };
        if !profile.starts_with("/interaction_profiles/") || profile.split('/').count() != 4 {
            return xr::Result::ERROR_PATH_UNSUPPORTED;
        }
        if i.count_suggested_bindings == 0 || i.suggested_bindings.is_null() {
            return xr::Result::ERROR_VALIDATION_FAILURE;
        }
        let mut list = Vec::new();
        for k in 0..i.count_suggested_bindings as usize {
            let b = &*i.suggested_bindings.add(k);
            let a = tri!(action(b.action));
            if a.instance != inst.handle {
                return xr::Result::ERROR_HANDLE_INVALID;
            }
            if ACTION_SETS.get(a.set).is_some_and(|s| s.attached.load(Ordering::Relaxed)) {
                return xr::Result::ERROR_ACTIONSETS_ALREADY_ATTACHED;
            }
            let Some(path) = inst.paths.name(b.binding.into_raw()) else { return xr::Result::ERROR_PATH_INVALID };
            // Only the profiles we map are checked; others are kept and unused.
            if (profile == TOUCH || profile == SIMPLE) && parse_binding(&profile, &path).is_none() {
                log::warn!("unsupported binding {path} for {profile}");
                return xr::Result::ERROR_PATH_UNSUPPORTED;
            }
            list.push((a.handle, b.binding.into_raw()));
        }
        let mut sug = inst.suggested.lock().unwrap();
        sug.retain(|(p, _)| *p != profile_id);
        sug.push((profile_id, list));
        xr::Result::SUCCESS
    })
}

#[derive(Clone, Copy, Default)]
pub struct Cached {
    pub b: bool,
    pub f: f32,
    pub v: [f32; 2],
    pub active: bool,
    pub changed: bool,
    pub last_change: i64,
}

#[derive(Default)]
pub struct SessionInput {
    pub attached: bool,
    pub sets: Vec<Arc<ActionSet>>,
    /// The profile in use (its path id), if any suggested binding matched.
    pub profile: Option<u64>,
    pub bindings: HashMap<u64, Vec<(usize, Input, u64)>>,
    /// Per action: left, right, either.
    pub states: HashMap<u64, [Cached; 3]>,
    pub focused: bool,
    /// The left menu button as the app last synced it, for the log.
    pub menu_seen: bool,
}

pub unsafe extern "system" fn attach_session_action_sets(h: xr::Session, info: *const xr::SessionActionSetsAttachInfo) -> xr::Result {
    guard("xrAttachSessionActionSets", || {
        let s = tri!(api::session(h));
        if info.is_null() || (*info).ty != xr::StructureType::SESSION_ACTION_SETS_ATTACH_INFO {
            return xr::Result::ERROR_VALIDATION_FAILURE;
        }
        let mut inner = s.inner.lock().unwrap();
        if inner.input.attached {
            return xr::Result::ERROR_ACTIONSETS_ALREADY_ATTACHED;
        }
        let i = &*info;
        let mut sets = Vec::new();
        for k in 0..i.count_action_sets as usize {
            let Some(set) = ACTION_SETS.get((*i.action_sets.add(k)).into_raw()) else { return xr::Result::ERROR_HANDLE_INVALID };
            sets.push(set);
        }
        for set in &sets {
            set.attached.store(true, Ordering::Relaxed);
        }
        let inst = &s.instance;
        let sug = inst.suggested.lock().unwrap();
        let pick = [TOUCH, SIMPLE].iter().find_map(|name| {
            let id = inst.paths.intern(name);
            sug.iter().find(|(p, _)| *p == id).map(|(_, list)| (id, *name, list.clone()))
        });
        let mut bindings: HashMap<u64, Vec<(usize, Input, u64)>> = HashMap::new();
        if let Some((id, name, list)) = &pick {
            for (action, path) in list {
                let Some(pname) = inst.paths.name(*path) else { continue };
                if let Some((hand, input)) = parse_binding(name, &pname) {
                    bindings.entry(*action).or_default().push((hand, input, *path));
                }
            }
            log::info!("interaction profile {name} ({} bound actions)", bindings.len());
            inner.input.profile = Some(*id);
        } else {
            log::warn!("the app suggested no bindings for Touch or simple controllers; it gets no controller input");
        }
        drop(sug);
        inner.input.sets = sets;
        inner.input.bindings = bindings;
        inner.input.attached = true;
        if inner.input.profile.is_some() {
            inst.push(Event::ProfileChanged { session: s.handle });
        }
        xr::Result::SUCCESS
    })
}

pub unsafe extern "system" fn get_current_interaction_profile(
    h: xr::Session,
    top: xr::Path,
    out: *mut xr::InteractionProfileState,
) -> xr::Result {
    let s = tri!(api::session(h));
    if out.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    let inner = s.inner.lock().unwrap();
    if !inner.input.attached {
        return xr::Result::ERROR_ACTIONSET_NOT_ATTACHED;
    }
    let Some(name) = s.instance.paths.name(top.into_raw()) else { return xr::Result::ERROR_PATH_INVALID };
    let p = if hand_of(&name).is_some() { inner.input.profile.unwrap_or(0) } else { 0 };
    (*out).interaction_profile = xr::Path::from_raw(p);
    xr::Result::SUCCESS
}

/// The value of one input on one hand: (bool, float, vec2).
fn read(hand: &proto::Hand, input: Input) -> (bool, f32, [f32; 2]) {
    use proto::button as b;
    let bit = |m: u32| {
        let on = hand.buttons & m != 0;
        (on, on as u8 as f32, [0.0, 0.0])
    };
    match input {
        Input::Trigger => (hand.trigger > 0.5, hand.trigger, [0.0, 0.0]),
        Input::Squeeze => (hand.squeeze > 0.5, hand.squeeze, [0.0, 0.0]),
        Input::Stick => {
            let m = (hand.stick[0] * hand.stick[0] + hand.stick[1] * hand.stick[1]).sqrt();
            (m > 0.5, m, hand.stick)
        }
        Input::StickX => (hand.stick[0].abs() > 0.5, hand.stick[0], [0.0, 0.0]),
        Input::StickY => (hand.stick[1].abs() > 0.5, hand.stick[1], [0.0, 0.0]),
        Input::TriggerTouch => bit(b::TRIGGER_TOUCH),
        Input::StickClick => bit(b::STICK),
        Input::StickTouch => bit(b::STICK_TOUCH),
        Input::ThumbrestTouch => bit(b::THUMBREST_TOUCH),
        Input::Primary => bit(b::PRIMARY),
        Input::PrimaryTouch => bit(b::PRIMARY_TOUCH),
        Input::Secondary => bit(b::SECONDARY),
        Input::SecondaryTouch => bit(b::SECONDARY_TOUCH),
        Input::Menu => bit(b::MENU),
        Input::System => bit(b::SYSTEM),
        Input::Grip | Input::Aim | Input::Haptic => (false, 0.0, [0.0, 0.0]),
    }
}

pub unsafe extern "system" fn sync_actions(h: xr::Session, info: *const xr::ActionsSyncInfo) -> xr::Result {
    guard("xrSyncActions", || {
        let s = tri!(api::session(h));
        if info.is_null() || (*info).ty != xr::StructureType::ACTIONS_SYNC_INFO {
            return xr::Result::ERROR_VALIDATION_FAILURE;
        }
        let tick = s.instance.conn.state().ticks.back().copied();
        let mut inner = s.inner.lock().unwrap();
        if !inner.input.attached {
            return xr::Result::ERROR_ACTIONSET_NOT_ATTACHED;
        }
        let i = &*info;
        let mut active_sets: Vec<(u64, u64)> = Vec::new();
        for k in 0..i.count_active_action_sets as usize {
            let a = &*i.active_action_sets.add(k);
            let set = a.action_set.into_raw();
            if !inner.input.sets.iter().any(|x| x.handle == set) {
                return xr::Result::ERROR_ACTIONSET_NOT_ATTACHED;
            }
            active_sets.push((set, a.subaction_path.into_raw()));
        }
        let focused = inner.state == xr::SessionState::FOCUSED;
        inner.input.focused = focused;
        // Logged so a press that goes nowhere can be traced: did the app sync it, focused?
        let menu = tick.is_some_and(|t| t.hands[0].buttons & proto::button::MENU != 0);
        if menu != inner.input.menu_seen {
            inner.input.menu_seen = menu;
            log::info!("menu button {} (app focused: {focused})", if menu { "down" } else { "up" });
        }
        let now = tick.map_or_else(api::now_ns, |t| t.display_time);
        let input = &mut inner.input;
        let sets = input.sets.clone();
        for set in &sets {
            let set_sub = active_sets.iter().filter(|(h, _)| *h == set.handle).map(|(_, p)| *p).collect::<Vec<_>>();
            let set_active = focused && !set_sub.is_empty();
            for a in set.actions.lock().unwrap().iter() {
                let binds = input.bindings.get(&a.handle).cloned().unwrap_or_default();
                let mut next = [Cached::default(); 3];
                for (hand, slot) in next.iter_mut().take(2).enumerate() {
                    let hand_path = s.instance.paths.intern(HANDS[hand]);
                    let wanted = set_sub.iter().any(|p| *p == 0 || *p == hand_path);
                    let Some(t) = tick.filter(|_| set_active && wanted) else { continue };
                    let hs = &t.hands[hand];
                    let mut any = false;
                    for (bh, input, _) in binds.iter().filter(|(bh, _, _)| *bh == hand) {
                        let _ = bh;
                        any = true;
                        let (b, f, v) = read(hs, *input);
                        slot.b |= b;
                        if f.abs() > slot.f.abs() {
                            slot.f = f;
                        }
                        if v[0] * v[0] + v[1] * v[1] > slot.v[0] * slot.v[0] + slot.v[1] * slot.v[1] {
                            slot.v = v;
                        }
                    }
                    slot.active = any && hs.flags & proto::hand::ACTIVE != 0;
                    if !slot.active {
                        *slot = Cached::default();
                    }
                }
                // Either hand: the stronger of the two.
                let (l, r) = (next[0], next[1]);
                next[2] = Cached {
                    b: l.b || r.b,
                    f: if l.f.abs() >= r.f.abs() { l.f } else { r.f },
                    v: if l.v[0] * l.v[0] + l.v[1] * l.v[1] >= r.v[0] * r.v[0] + r.v[1] * r.v[1] { l.v } else { r.v },
                    active: l.active || r.active,
                    ..Default::default()
                };
                let prev = input.states.get(&a.handle).copied().unwrap_or_default();
                for k in 0..3 {
                    let p = prev[k];
                    let n = &mut next[k];
                    let changed = n.active
                        && p.active
                        && match a.ty {
                            xr::ActionType::BOOLEAN_INPUT => n.b != p.b,
                            xr::ActionType::FLOAT_INPUT => n.f != p.f,
                            xr::ActionType::VECTOR2F_INPUT => n.v != p.v,
                            _ => false,
                        };
                    n.changed = changed;
                    n.last_change = if changed || (n.active && !p.active) { now } else { p.last_change };
                }
                input.states.insert(a.handle, next);
            }
        }
        if focused {
            xr::Result::SUCCESS
        } else {
            xr::Result::SESSION_NOT_FOCUSED
        }
    })
}

/// The cached state of `action` for `sub` (a hand path, or 0 for either).
fn state_for(s: &api::Session, inner: &SessionInner, info: *const xr::ActionStateGetInfo, ty: xr::ActionType) -> Result<Cached, xr::Result> {
    if info.is_null() {
        return Err(xr::Result::ERROR_VALIDATION_FAILURE);
    }
    let a = action(unsafe { (*info).action })?;
    if a.ty != ty {
        return Err(xr::Result::ERROR_ACTION_TYPE_MISMATCH);
    }
    if !inner.input.sets.iter().any(|x| x.handle == a.set) {
        return Err(xr::Result::ERROR_ACTIONSET_NOT_ATTACHED);
    }
    let sub = unsafe { (*info).subaction_path.into_raw() };
    let k = if sub == 0 {
        2
    } else {
        if !a.subactions.contains(&sub) {
            return Err(xr::Result::ERROR_PATH_UNSUPPORTED);
        }
        match s.instance.paths.name(sub).as_deref().and_then(hand_of) {
            Some(h) => h,
            None => return Ok(Cached::default()),
        }
    };
    Ok(inner.input.states.get(&a.handle).map(|st| st[k]).unwrap_or_default())
}

pub unsafe extern "system" fn get_action_state_boolean(h: xr::Session, info: *const xr::ActionStateGetInfo, out: *mut xr::ActionStateBoolean) -> xr::Result {
    let s = tri!(api::session(h));
    let inner = s.inner.lock().unwrap();
    let c = tri!(state_for(&s, &inner, info, xr::ActionType::BOOLEAN_INPUT));
    if out.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    let o = &mut *out;
    o.current_state = c.b.into();
    o.changed_since_last_sync = c.changed.into();
    o.last_change_time = xr::Time::from_nanos(c.last_change);
    o.is_active = c.active.into();
    xr::Result::SUCCESS
}

pub unsafe extern "system" fn get_action_state_float(h: xr::Session, info: *const xr::ActionStateGetInfo, out: *mut xr::ActionStateFloat) -> xr::Result {
    let s = tri!(api::session(h));
    let inner = s.inner.lock().unwrap();
    let c = tri!(state_for(&s, &inner, info, xr::ActionType::FLOAT_INPUT));
    if out.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    let o = &mut *out;
    o.current_state = c.f;
    o.changed_since_last_sync = c.changed.into();
    o.last_change_time = xr::Time::from_nanos(c.last_change);
    o.is_active = c.active.into();
    xr::Result::SUCCESS
}

pub unsafe extern "system" fn get_action_state_vector2f(
    h: xr::Session,
    info: *const xr::ActionStateGetInfo,
    out: *mut xr::ActionStateVector2f,
) -> xr::Result {
    let s = tri!(api::session(h));
    let inner = s.inner.lock().unwrap();
    let c = tri!(state_for(&s, &inner, info, xr::ActionType::VECTOR2F_INPUT));
    if out.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    let o = &mut *out;
    o.current_state = xr::Vector2f { x: c.v[0], y: c.v[1] };
    o.changed_since_last_sync = c.changed.into();
    o.last_change_time = xr::Time::from_nanos(c.last_change);
    o.is_active = c.active.into();
    xr::Result::SUCCESS
}

pub unsafe extern "system" fn get_action_state_pose(h: xr::Session, info: *const xr::ActionStateGetInfo, out: *mut xr::ActionStatePose) -> xr::Result {
    let s = tri!(api::session(h));
    let inner = s.inner.lock().unwrap();
    let c = tri!(state_for(&s, &inner, info, xr::ActionType::POSE_INPUT));
    if out.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    (*out).is_active = c.active.into();
    xr::Result::SUCCESS
}

/// Where a pose action's controller is, in stage space, if the action is active for it.
pub fn action_pose(a: &Action, sub: u64, inner: &mut SessionInner, tick: Option<&proto::Tick>) -> Option<Pose> {
    action_motion(a, sub, inner, tick).map(|(p, _)| p)
}

/// The same, with how fast that pose moves.
pub fn action_motion(a: &Action, sub: u64, inner: &mut SessionInner, tick: Option<&proto::Tick>) -> Option<(Pose, proto::Velocity)> {
    let tick = tick?;
    let binds = inner.input.bindings.get(&a.handle)?;
    let states = inner.input.states.get(&a.handle)?;
    let paths_hand = |p: u64| -> Option<usize> {
        let inst = api::INSTANCES.get(a.instance)?;
        inst.paths.name(p).as_deref().and_then(hand_of)
    };
    let want = if sub == 0 { None } else { Some(paths_hand(sub)?) };
    let (hand, input, _) = binds
        .iter()
        .filter(|(h, i, _)| matches!(i, Input::Grip | Input::Aim) && want.is_none_or(|w| w == *h))
        .find(|(h, _, _)| states[*h].active)?;
    let hs = &tick.hands[*hand];
    Some(if *input == Input::Aim { (Pose::from_wire(&hs.aim), hs.aim_velocity) } else { (Pose::from_wire(&hs.grip), hs.grip_velocity) })
}

pub unsafe extern "system" fn enumerate_bound_sources_for_action(
    h: xr::Session,
    info: *const xr::BoundSourcesForActionEnumerateInfo,
    capacity: u32,
    count: *mut u32,
    out: *mut xr::Path,
) -> xr::Result {
    let s = tri!(api::session(h));
    if info.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    let a = tri!(action((*info).action));
    let inner = s.inner.lock().unwrap();
    if !inner.input.attached {
        return xr::Result::ERROR_ACTIONSET_NOT_ATTACHED;
    }
    let paths: Vec<u64> = inner.input.bindings.get(&a.handle).map(|b| b.iter().map(|(_, _, p)| *p).collect()).unwrap_or_default();
    enumerate(capacity, count, out, paths.len(), |i, p| *p = xr::Path::from_raw(paths[i]))
}

pub unsafe extern "system" fn get_input_source_localized_name(
    h: xr::Session,
    info: *const xr::InputSourceLocalizedNameGetInfo,
    capacity: u32,
    count: *mut u32,
    buffer: *mut c_char,
) -> xr::Result {
    let s = tri!(api::session(h));
    if info.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    let Some(path) = s.instance.paths.name((*info).source_path.into_raw()) else { return xr::Result::ERROR_PATH_INVALID };
    let flags = (*info).which_components;
    let mut parts = Vec::new();
    if flags.contains(xr::InputSourceLocalizedNameFlags::USER_PATH) {
        parts.push(if path.starts_with(HANDS[0]) { "Left hand" } else { "Right hand" }.to_string());
    }
    if flags.contains(xr::InputSourceLocalizedNameFlags::INTERACTION_PROFILE) {
        parts.push("Touch controller".to_string());
    }
    if flags.contains(xr::InputSourceLocalizedNameFlags::COMPONENT) {
        parts.push(path.rsplit("/input/").next().unwrap_or(&path).replace('/', " "));
    }
    let name = parts.join(" ");
    let bytes: Vec<c_char> = name.bytes().map(|b| b as c_char).chain(std::iter::once(0)).collect();
    enumerate(capacity, count, buffer, bytes.len(), |i, c| *c = bytes[i])
}

/// The hands a haptic action reaches.
fn haptic_hands(s: &api::Session, inner: &SessionInner, info: *const xr::HapticActionInfo) -> Result<Vec<usize>, xr::Result> {
    if info.is_null() {
        return Err(xr::Result::ERROR_VALIDATION_FAILURE);
    }
    let a = action(unsafe { (*info).action })?;
    if a.ty != xr::ActionType::VIBRATION_OUTPUT {
        return Err(xr::Result::ERROR_ACTION_TYPE_MISMATCH);
    }
    if !inner.input.sets.iter().any(|x| x.handle == a.set) {
        return Err(xr::Result::ERROR_ACTIONSET_NOT_ATTACHED);
    }
    let sub = unsafe { (*info).subaction_path.into_raw() };
    let want = if sub == 0 {
        None
    } else {
        if !a.subactions.contains(&sub) {
            return Err(xr::Result::ERROR_PATH_UNSUPPORTED);
        }
        s.instance.paths.name(sub).as_deref().and_then(hand_of)
    };
    let mut hands: Vec<usize> = inner
        .input
        .bindings
        .get(&a.handle)
        .map(|b| b.iter().filter(|(_, i, _)| *i == Input::Haptic).map(|(h, _, _)| *h).collect())
        .unwrap_or_default();
    hands.sort();
    hands.dedup();
    hands.retain(|h| want.is_none_or(|w| w == *h));
    Ok(hands)
}

pub unsafe extern "system" fn apply_haptic_feedback(
    h: xr::Session,
    info: *const xr::HapticActionInfo,
    feedback: *const xr::HapticBaseHeader,
) -> xr::Result {
    guard("xrApplyHapticFeedback", || {
        let s = tri!(api::session(h));
        let inner = s.inner.lock().unwrap();
        let hands = tri!(haptic_hands(&s, &inner, info));
        if feedback.is_null() || (*feedback).ty != xr::StructureType::HAPTIC_VIBRATION {
            return xr::Result::ERROR_VALIDATION_FAILURE;
        }
        let focused = inner.state == xr::SessionState::FOCUSED;
        drop(inner);
        if !focused {
            return xr::Result::SESSION_NOT_FOCUSED;
        }
        let v = &*(feedback as *const xr::HapticVibration);
        let d = v.duration.as_nanos();
        let duration_ns = if d <= 0 { 20_000_000 } else { d.min(5_000_000_000) };
        for hand in hands {
            s.instance.conn.send(
                &proto::Haptic {
                    kind: proto::kind::HAPTIC,
                    hand: hand as u32,
                    amplitude: v.amplitude.clamp(0.0, 1.0),
                    frequency: v.frequency.max(0.0),
                    duration_ns,
                },
                &[],
            );
        }
        xr::Result::SUCCESS
    })
}

pub unsafe extern "system" fn stop_haptic_feedback(h: xr::Session, info: *const xr::HapticActionInfo) -> xr::Result {
    let s = tri!(api::session(h));
    let inner = s.inner.lock().unwrap();
    let hands = tri!(haptic_hands(&s, &inner, info));
    drop(inner);
    for hand in hands {
        s.instance.conn.send(
            &proto::Haptic { kind: proto::kind::HAPTIC, hand: hand as u32, amplitude: 0.0, frequency: 0.0, duration_ns: 0 },
            &[],
        );
    }
    xr::Result::SUCCESS
}
