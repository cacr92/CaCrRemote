//! Port of `libs/controller/src/mobile_game_layout.cpp`.
//!
//! `UpdateGameLayout` takes a JSON request holding the saved library and the
//! viewport size in logical points, optionally applies one editor operation,
//! and returns the projected controls, editor choices and updated library.
//! The output is byte-compatible with the C++ version, including nlohmann's
//! ASCII-escaped dump and Grisu2 floats.

use cacrremote_wire::nlohmann_float::{to_json_string, to_json_string_ascii};
use serde_json::{Map, Value};

const PROFILE_LIMIT: usize = 12;
const MIN_SIZE: i32 = 50;
const MAX_SIZE: i32 = 300;
/// `kGameButtonLimit` in `mobile_game_layout.h`.
pub const GAME_BUTTON_LIMIT: usize = 12;

/// Read result of a JSON field: `Err` mirrors the `json::exception` that makes
/// `UpdateGameLayout` return an empty string.
type Read<T> = Result<T, ()>;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Placement {
    pos: [i32; 2],
    size: i32,
}

impl Default for Placement {
    fn default() -> Self {
        Self {
            pos: [-1, -1],
            size: 100,
        }
    }
}

#[derive(Clone)]
struct Button {
    key: i32,
    placement: Placement,
}

#[derive(Clone)]
struct Profile {
    name: String,
    dirs: [i32; 4],
    stick: Placement,
    buttons: Vec<Button>,
}

#[derive(Clone)]
struct Library {
    active: i32,
    profiles: Vec<Profile>,
}

/// Windows virtual-key codes offered by the mobile editor.
fn keyboard_choices() -> Vec<(i32, String)> {
    let mut choices: Vec<(i32, String)> = vec![
        (32, "Space".to_string()),
        (16, "Shift".to_string()),
        (17, "Ctrl".to_string()),
        (18, "Alt".to_string()),
        (9, "Tab".to_string()),
        (13, "Enter".to_string()),
        (27, "Esc".to_string()),
        (37, "←".to_string()),
        (38, "↑".to_string()),
        (39, "→".to_string()),
        (40, "↓".to_string()),
    ];
    for key in b'A'..=b'Z' {
        choices.push((i32::from(key), char::from(key).to_string()));
    }
    for key in b'0'..=b'9' {
        choices.push((i32::from(key), char::from(key).to_string()));
    }
    for index in 0..24 {
        choices.push((112 + index, format!("F{}", index + 1)));
    }
    for index in 0..10 {
        choices.push((96 + index, format!("Num{}", index)));
    }
    choices.extend(
        [
            (106, "Num *"),
            (107, "Num +"),
            (109, "Num -"),
            (110, "Num ."),
            (111, "Num /"),
            (8, "Backspace"),
            (20, "CapsLock"),
            (45, "Insert"),
            (46, "Delete"),
            (36, "Home"),
            (35, "End"),
            (33, "PageUp"),
            (34, "PageDown"),
            (192, "`"),
            (189, "-"),
            (187, "="),
            (219, "["),
            (221, "]"),
            (220, "\\"),
            (186, ";"),
            (222, "'"),
            (188, ","),
            (190, "."),
            (191, "/"),
        ]
        .map(|(key, label)| (key, label.to_string())),
    );
    choices
}

fn valid_key(key: i32) -> bool {
    keyboard_choices().iter().any(|choice| choice.0 == key)
}

fn valid_button(key: i32) -> bool {
    valid_key(key) || (-3..=-1).contains(&key)
}

fn valid_placement(placement: &Placement) -> bool {
    let [x, y] = placement.pos;
    (MIN_SIZE..=MAX_SIZE).contains(&placement.size)
        && ((x == -1 && y == -1) || ((0..=1000).contains(&x) && (0..=1000).contains(&y)))
}

fn valid(library: &Library) -> bool {
    if library.profiles.is_empty()
        || library.profiles.len() > PROFILE_LIMIT
        || library.active < 0
        || library.active as usize >= library.profiles.len()
    {
        return false;
    }
    for profile in &library.profiles {
        if profile.name.is_empty()
            || profile.name.len() > 64
            || profile.buttons.len() > GAME_BUTTON_LIMIT
            || !valid_placement(&profile.stick)
            || !profile.dirs.iter().all(|key| valid_key(*key))
        {
            return false;
        }
        for button in &profile.buttons {
            if !valid_button(button.key) || !valid_placement(&button.placement) {
                return false;
            }
        }
    }
    true
}

/// nlohmann's `get<int>`: integers truncate to 32 bits, floats truncate toward
/// zero, every other type is a type error.
fn json_int(value: &Value) -> Option<i32> {
    match value {
        Value::Number(number) => {
            if let Some(signed) = number.as_i64() {
                Some(signed as i32)
            } else if let Some(unsigned) = number.as_u64() {
                Some(unsigned as i32)
            } else {
                number.as_f64().map(|float| float as i32)
            }
        }
        _ => None,
    }
}

fn get_i32(object: &Value, key: &str, default: i32) -> Read<i32> {
    match object.get(key) {
        Some(value) => json_int(value).ok_or(()),
        None => Ok(default),
    }
}

fn get_f64(object: &Value, key: &str, default: f64) -> Read<f64> {
    match object.get(key) {
        Some(value) => value.as_f64().ok_or(()),
        None => Ok(default),
    }
}

fn get_required_f64(object: &Value, key: &str) -> Read<f64> {
    object.get(key).and_then(Value::as_f64).ok_or(())
}

fn get_string(object: &Value, key: &str, default: &str) -> Read<String> {
    match object.get(key) {
        Some(Value::String(text)) => Ok(text.clone()),
        Some(_) => Err(()),
        None => Ok(default.to_string()),
    }
}

fn placement_from_json(value: &Value, offset: usize) -> Read<Placement> {
    let array = value.as_array().ok_or(())?;
    if array.len() <= offset + 1 {
        return Err(());
    }
    let pos = [
        json_int(&array[offset]).ok_or(())?,
        json_int(&array[offset + 1]).ok_or(())?,
    ];
    let size = if array.len() > offset + 2 {
        json_int(&array[offset + 2]).ok_or(())?
    } else {
        100
    };
    Ok(Placement { pos, size })
}

fn button_from_json(value: &Value) -> Read<Button> {
    let array = value.as_array().ok_or(())?;
    if array.is_empty() {
        return Err(());
    }
    Ok(Button {
        key: json_int(&array[0]).ok_or(())?,
        placement: placement_from_json(value, 1)?,
    })
}

fn dirs_from_json(value: &Value) -> Read<[i32; 4]> {
    let array = value.as_array().ok_or(())?;
    if array.len() < 4 {
        return Err(());
    }
    let mut dirs = [0; 4];
    for (index, slot) in dirs.iter_mut().enumerate() {
        *slot = json_int(&array[index]).ok_or(())?;
    }
    Ok(dirs)
}

fn profile_from_json(value: &Value) -> Read<Profile> {
    let object = value.as_object().ok_or(())?;
    let name = match object.get("name") {
        Some(Value::String(text)) => text.clone(),
        _ => return Err(()),
    };
    Ok(Profile {
        name,
        dirs: dirs_from_json(object.get("dirs").ok_or(())?)?,
        stick: placement_from_json(object.get("stick").ok_or(())?, 0)?,
        buttons: match object.get("buttons") {
            Some(Value::Array(buttons)) => buttons
                .iter()
                .map(button_from_json)
                .collect::<Read<Vec<_>>>()?,
            _ => return Err(()),
        },
    })
}

fn library_from_json(value: &Value) -> Read<Library> {
    let object = value.as_object().ok_or(())?;
    let active = json_int(object.get("active").ok_or(())?).ok_or(())?;
    let profiles = match object.get("profiles") {
        Some(Value::Array(profiles)) => profiles
            .iter()
            .map(profile_from_json)
            .collect::<Read<Vec<_>>>()?,
        _ => return Err(()),
    };
    Ok(Library { active, profiles })
}

/// `Load`: a missing or invalid `saved` library falls back to the default WASD
/// profile. A wrong-typed `saved` field is an error, not a fallback.
fn load(request: &Value) -> Read<Library> {
    let saved = get_string(request, "saved", "")?;
    if !saved.is_empty() && saved.len() < 8192 {
        if let Ok(parsed) = serde_json::from_str::<Value>(&saved) {
            if let Ok(library) = library_from_json(&parsed) {
                if valid(&library) {
                    return Ok(library);
                }
            }
        }
    }
    let first = get_i32(request, "first", 32)?;
    let second = get_i32(request, "second", 82)?;
    let profile = Profile {
        name: "WASD".to_string(),
        dirs: [b'W' as i32, b'A' as i32, b'S' as i32, b'D' as i32],
        stick: Placement::default(),
        buttons: vec![
            Button {
                key: -1,
                placement: Placement::default(),
            },
            Button {
                key: -2,
                placement: Placement::default(),
            },
            Button {
                key: if valid_key(first) { first } else { 32 },
                placement: Placement::default(),
            },
            Button {
                key: if valid_key(second) { second } else { 82 },
                placement: Placement::default(),
            },
        ],
    };
    Ok(Library {
        active: 0,
        profiles: vec![profile],
    })
}

fn edit(library: &mut Library, request: &Value, w: f64, h: f64) -> Read<()> {
    let op = get_string(request, "op", "")?;
    let id = get_i32(request, "id", 0)?;
    let key = get_i32(request, "key", 0)?;
    let button =
        id >= 3 && ((id - 3) as usize) < library.profiles[library.active as usize].buttons.len();

    if op == "select" && id >= 0 && (id as usize) < library.profiles.len() {
        library.active = id;
    }
    if op == "copy" || op == "rename" {
        let name = get_string(request, "name", "")?;
        if name.is_empty() || name.len() > 64 {
            return Ok(());
        }
        if library.profiles.iter().any(|other| other.name == name) {
            return Ok(());
        }
        let active = library.active as usize;
        if op == "rename" {
            library.profiles[active].name = name;
        } else if library.profiles.len() < PROFILE_LIMIT {
            let mut copy = library.profiles[active].clone();
            copy.name = name;
            library.profiles.push(copy);
            library.active = library.profiles.len() as i32 - 1;
        }
    } else if op == "deleteProfile" && library.profiles.len() > 1 {
        library.profiles.remove(library.active as usize);
        library.active = library.active.min(library.profiles.len() as i32 - 1);
    } else if op == "direction" && (0..4).contains(&id) && valid_key(key) {
        library.profiles[library.active as usize].dirs[id as usize] = key;
    } else if op == "add"
        && library.profiles[library.active as usize].buttons.len() < GAME_BUTTON_LIMIT
        && valid_button(key)
    {
        library.profiles[library.active as usize]
            .buttons
            .push(Button {
                key,
                placement: Placement::default(),
            });
    } else if op == "bind" && button && valid_button(key) {
        library.profiles[library.active as usize].buttons[(id - 3) as usize].key = key;
    } else if op == "remove" && button {
        library.profiles[library.active as usize]
            .buttons
            .remove((id - 3) as usize);
    } else if (op == "move" || op == "resize") && (id == 1 || button) {
        let active = library.active as usize;
        let placement = if id == 1 {
            &mut library.profiles[active].stick
        } else {
            &mut library.profiles[active].buttons[(id - 3) as usize].placement
        };
        let bounds = travel(w, h, radius(id, placement.size));
        if op == "move" {
            let x = get_required_f64(request, "x")?;
            let y = get_required_f64(request, "y")?;
            placement.pos = bounds.encode(Point { x, y });
        } else {
            let size = get_i32(request, "size", 0)?;
            if !(MIN_SIZE..=MAX_SIZE).contains(&size) || size == placement.size {
                return Ok(());
            }
            if placement.pos[0] >= 0 {
                let center = bounds.decode(placement.pos[0], placement.pos[1]);
                placement.pos = travel(w, h, radius(id, size)).encode(center);
            }
            placement.size = size;
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct Point {
    x: f64,
    y: f64,
}

#[derive(Clone, Copy)]
struct Bounds {
    left: f64,
    top: f64,
    right: f64,
    bottom: f64,
}

impl Bounds {
    fn clamp(&self, point: Point) -> Point {
        Point {
            x: clamp_f64(point.x, self.left, self.right),
            y: clamp_f64(point.y, self.top, self.bottom),
        }
    }

    fn encode(&self, point: Point) -> [i32; 2] {
        let point = self.clamp(point);
        [
            lround(1000.0 * (point.x - self.left) / (self.right - self.left).max(1.0)),
            lround(1000.0 * (point.y - self.top) / (self.bottom - self.top).max(1.0)),
        ]
    }

    fn decode(&self, x: i32, y: i32) -> Point {
        Point {
            x: self.left + (self.right - self.left) * f64::from(x) / 1000.0,
            y: self.top + (self.bottom - self.top) * f64::from(y) / 1000.0,
        }
    }
}

/// `std::clamp` with the same NaN behavior as the C++ standard library.
fn clamp_f64(value: f64, low: f64, high: f64) -> f64 {
    if value < low {
        low
    } else if high < value {
        high
    } else {
        value
    }
}

/// `std::lround` for the bounded values this layout produces.
fn lround(value: f64) -> i32 {
    value.round() as i32
}

fn travel(w: f64, h: f64, r: f64) -> Bounds {
    let left = (w / 2.0).min(r + 4.0);
    let top = (h / 2.0).min(r + 54.0);
    Bounds {
        left,
        top,
        right: left.max(w - r - 4.0),
        bottom: top.max(h - r - 4.0),
    }
}

fn radius(id: i32, size: i32) -> f64 {
    (if id == 1 { 56.0 } else { 26.0 }) * f64::from(size) / 100.0
}

struct Control {
    id: i32,
    key: i32,
    size: i32,
    x: f64,
    y: f64,
    r: f64,
    placed: bool,
}

fn project(profile: &Profile, w: f64, h: f64) -> Vec<Control> {
    let project_one = |id: i32, key: i32, placement: &Placement, initial: Point| {
        let r = radius(id, placement.size);
        let bounds = travel(w, h, r);
        let point = if placement.pos[0] < 0 {
            bounds.clamp(initial)
        } else {
            bounds.decode(placement.pos[0], placement.pos[1])
        };
        Control {
            id,
            key,
            size: placement.size,
            x: point.x,
            y: point.y,
            r,
            placed: id == 1,
        }
    };

    let mut controls = vec![project_one(
        1,
        0,
        &profile.stick,
        Point {
            x: 72.0,
            y: h - 72.0,
        },
    )];
    for (index, button) in profile.buttons.iter().enumerate() {
        // Keep the original four controls in their familiar two-by-two
        // arrangement; grow extra pairs to the left.
        let column = if index >= 4 {
            index / 2
        } else {
            usize::from(index == 1 || index == 2)
        };
        let row = if index >= 4 {
            index % 2
        } else {
            usize::from(index >= 2)
        };
        controls.push(project_one(
            index as i32 + 3,
            button.key,
            &button.placement,
            Point {
                x: w - 42.0 - 58.0 * column as f64,
                y: h - 42.0 - 58.0 * row as f64,
            },
        ));
    }

    // Reserve the stick and explicitly placed buttons before laying out
    // automatic buttons. Re-evaluate collisions after rotation, retaining
    // saved positions.
    for manual in [true, false] {
        for index in 1..controls.len() {
            if (profile.buttons[index - 1].placement.pos[0] >= 0) != manual {
                continue;
            }
            let r = controls[index].r;
            let center = Point {
                x: controls[index].x,
                y: controls[index].y,
            };
            let free = |point: Point, controls: &[Control]| {
                !controls.iter().any(|other| {
                    other.placed && (point.x - other.x).hypot(point.y - other.y) < r + other.r + 2.0
                })
            };
            if !free(center, &controls) {
                let bounds = travel(w, h, r);
                let mut best = f64::MAX;
                let mut result = center;
                let mut y = bounds.bottom;
                while y >= bounds.top {
                    let mut x = bounds.right;
                    while x >= bounds.left {
                        let distance = (x - center.x).hypot(y - center.y);
                        let candidate = Point { x, y };
                        if distance < best && free(candidate, &controls) {
                            best = distance;
                            result = candidate;
                        }
                        x -= 14.0;
                    }
                    y -= 14.0;
                }
                controls[index].x = result.x;
                controls[index].y = result.y;
            }
            controls[index].placed = true;
        }
    }
    controls
}

fn append_placement(array: &mut Vec<Value>, placement: Placement) {
    array.push(Value::from(placement.pos[0]));
    array.push(Value::from(placement.pos[1]));
    if placement.size != 100 {
        array.push(Value::from(placement.size));
    }
}

fn library_value(library: &Library) -> Value {
    let profiles = library
        .profiles
        .iter()
        .map(|profile| {
            let mut object = Map::new();
            object.insert(
                "buttons".to_string(),
                Value::Array(
                    profile
                        .buttons
                        .iter()
                        .map(|button| {
                            let mut array = vec![Value::from(button.key)];
                            append_placement(&mut array, button.placement);
                            Value::Array(array)
                        })
                        .collect(),
                ),
            );
            object.insert(
                "dirs".to_string(),
                Value::Array(profile.dirs.iter().map(|key| Value::from(*key)).collect()),
            );
            object.insert("name".to_string(), Value::from(profile.name.clone()));
            let mut stick = Vec::new();
            append_placement(&mut stick, profile.stick);
            object.insert("stick".to_string(), Value::Array(stick));
            Value::Object(object)
        })
        .collect();
    let mut object = Map::new();
    object.insert("active".to_string(), Value::from(library.active));
    object.insert("profiles".to_string(), Value::Array(profiles));
    Value::Object(object)
}

fn render(library: &Library, w: f64, h: f64) -> String {
    let profile = &library.profiles[library.active as usize];

    let mut names = Vec::with_capacity(library.profiles.len());
    for item in &library.profiles {
        names.push(Value::from(item.name.clone()));
    }

    let mut controls = Vec::new();
    for control in project(profile, w, h) {
        let mut object = Map::new();
        object.insert("id".to_string(), Value::from(control.id));
        object.insert("key".to_string(), Value::from(control.key));
        object.insert("x".to_string(), Value::from(control.x));
        object.insert("y".to_string(), Value::from(control.y));
        object.insert("size".to_string(), Value::from(control.size));
        object.insert("radius".to_string(), Value::from(control.r));
        controls.push(Value::Object(object));
    }

    let keys = keyboard_choices()
        .into_iter()
        .map(|(key, label)| {
            let mut object = Map::new();
            object.insert("key".to_string(), Value::from(key));
            object.insert("label".to_string(), Value::from(label));
            Value::Object(object)
        })
        .collect();

    let mut output = Map::new();
    output.insert(
        "saved".to_string(),
        Value::from(to_json_string(&library_value(library))),
    );
    output.insert("keys".to_string(), Value::Array(keys));
    output.insert("active".to_string(), Value::from(library.active));
    output.insert("names".to_string(), Value::Array(names));
    output.insert(
        "dirs".to_string(),
        Value::Array(profile.dirs.iter().map(|key| Value::from(*key)).collect()),
    );
    output.insert("controls".to_string(), Value::Array(controls));
    output.insert("minSize".to_string(), Value::from(MIN_SIZE));
    output.insert("maxSize".to_string(), Value::from(MAX_SIZE));
    output.insert(
        "canAdd".to_string(),
        Value::Bool(profile.buttons.len() < GAME_BUTTON_LIMIT),
    );
    output.insert(
        "canCopy".to_string(),
        Value::Bool(library.profiles.len() < PROFILE_LIMIT),
    );
    to_json_string_ascii(&Value::Object(output))
}

/// Port of `UpdateGameLayout`. Invalid requests return an empty string.
pub fn update_game_layout(request: &str) -> String {
    update(request).unwrap_or_default()
}

fn update(request: &str) -> Read<String> {
    let value: Value = serde_json::from_str(request).map_err(|_| ())?;
    if !value.is_object() {
        return Err(());
    }
    let w = clamp_f64(get_f64(&value, "w", 640.0)?, 1.0, 4096.0);
    let h = clamp_f64(get_f64(&value, "h", 360.0)?, 1.0, 4096.0);
    let mut library = load(&value)?;
    edit(&mut library, &value, w, h)?;
    Ok(render(&library, w, h))
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn run(request: Value) -> Value {
        serde_json::from_str(&update_game_layout(&request.to_string()))
            .expect("layout output is JSON")
    }

    fn default_layout() -> Value {
        run(json!({}))
    }

    #[test]
    fn default_request_projects_wasd() {
        let layout = default_layout();
        assert_eq!(layout["active"], json!(0));
        assert_eq!(layout["names"], json!(["WASD"]));
        assert_eq!(layout["dirs"], json!([87, 65, 83, 68]));
        assert_eq!(layout["minSize"], json!(50));
        assert_eq!(layout["maxSize"], json!(300));
        assert_eq!(layout["canAdd"], json!(true));
        assert_eq!(layout["canCopy"], json!(true));
        assert_eq!(layout["keys"].as_array().map(Vec::len), Some(105));
        let controls = layout["controls"].as_array().expect("controls");
        assert_eq!(controls.len(), 5);
        let ids: Vec<i64> = controls
            .iter()
            .map(|control| control["id"].as_i64().unwrap_or_default())
            .collect();
        assert_eq!(ids, [1, 3, 4, 5, 6]);
        let saved = layout["saved"].as_str().expect("saved");
        assert_eq!(
            saved,
            r#"{"active":0,"profiles":[{"buttons":[[-1,-1,-1],[-2,-1,-1],[32,-1,-1],[82,-1,-1]],"dirs":[87,65,83,68],"name":"WASD","stick":[-1,-1]}]}"#
        );
    }

    #[test]
    fn invalid_requests_return_empty() {
        assert_eq!(update_game_layout(""), "");
        assert_eq!(update_game_layout("not json"), "");
        assert_eq!(update_game_layout("[]"), "");
        assert_eq!(update_game_layout("null"), "");
        assert_eq!(update_game_layout(r#"{"saved":1}"#), "");
        assert_eq!(update_game_layout(r#"{"op":1}"#), "");
        assert_eq!(update_game_layout(r#"{"w":"640"}"#), "");
        assert_eq!(
            update_game_layout(r#"{"op":"move","id":1,"x":"a","y":0}"#),
            ""
        );
        assert_eq!(update_game_layout(r#"{"op":"move","id":1}"#), "");
    }

    #[test]
    fn viewport_is_clamped() {
        assert_eq!(run(json!({"w": 0, "h": 0})), run(json!({"w": 1, "h": 1})));
        assert_eq!(
            run(json!({"w": 99999, "h": 99999})),
            run(json!({"w": 4096, "h": 4096}))
        );
    }

    #[test]
    fn saved_round_trip() {
        let first = default_layout();
        assert_eq!(run(json!({"saved": first["saved"]})), first);
    }

    #[test]
    fn invalid_saved_falls_back() {
        let layout = run(json!({"saved": "{\"active\":0}", "first": 65}));
        assert_eq!(layout["names"], json!(["WASD"]));
        assert_eq!(
            layout["saved"].as_str().unwrap_or_default(),
            r#"{"active":0,"profiles":[{"buttons":[[-1,-1,-1],[-2,-1,-1],[65,-1,-1],[82,-1,-1]],"dirs":[87,65,83,68],"name":"WASD","stick":[-1,-1]}]}"#
        );
    }

    #[test]
    fn editor_operations() {
        let added = run(json!({"op": "add", "key": 65}));
        assert_eq!(added["controls"].as_array().map(Vec::len), Some(6));
        assert!(added["saved"]
            .as_str()
            .unwrap_or_default()
            .contains("[65,-1,-1]"));

        let bound = run(json!({"op": "bind", "id": 3, "key": 66}));
        assert!(bound["saved"]
            .as_str()
            .unwrap_or_default()
            .contains("[[66,-1,-1]"));

        let removed = run(json!({"op": "remove", "id": 4}));
        assert_eq!(removed["controls"].as_array().map(Vec::len), Some(4));

        let directed = run(json!({"op": "direction", "id": 0, "key": 65}));
        assert_eq!(directed["dirs"], json!([65, 65, 83, 68]));
        let rejected = run(json!({"op": "direction", "id": 0, "key": 7}));
        assert_eq!(rejected["dirs"], json!([87, 65, 83, 68]));

        let copied = run(json!({"op": "copy", "name": "Two"}));
        assert_eq!(copied["names"], json!(["WASD", "Two"]));
        assert_eq!(copied["active"], json!(1));
        let duplicate = run(json!({"op": "copy", "name": "WASD"}));
        assert_eq!(duplicate["names"], json!(["WASD"]));

        let renamed = run(json!({"op": "rename", "name": "Renamed"}));
        assert_eq!(renamed["names"], json!(["Renamed"]));

        let moved = run(json!({"op": "move", "id": 1, "x": -1000.0, "y": 100000.0}));
        assert_eq!(moved["controls"][0]["x"], json!(60.0));
        assert_eq!(moved["controls"][0]["y"], json!(300.0));

        let resized = run(json!({"op": "resize", "id": 1, "size": 150}));
        assert_eq!(resized["controls"][0]["size"], json!(150));
        assert_eq!(resized["controls"][0]["radius"], json!(84.0));
        let rejected = run(json!({"op": "resize", "id": 1, "size": 40}));
        assert_eq!(rejected["controls"][0]["size"], json!(100));
    }

    #[test]
    fn deleting_the_only_profile_is_a_no_op() {
        assert_eq!(run(json!({"op": "deleteProfile"})), default_layout());
    }

    #[test]
    fn non_ascii_names_are_escaped() {
        let saved = r#"{"active":0,"profiles":[{"buttons":[],"dirs":[87,65,83,68],"name":"中文","stick":[-1,-1]}]}"#;
        let request = json!({"saved": saved});
        let output = update_game_layout(&request.to_string());
        assert!(output.is_ascii());
        assert!(output.contains("\\u4e2d\\u6587"));
        // Feeding the escaped library back must reproduce the same layout.
        let layout = run(request);
        assert_eq!(run(json!({"saved": layout["saved"]})), layout);
    }
}
