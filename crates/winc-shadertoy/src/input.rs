//! 画布输入事件（指针 / 键盘）与 `iMouse` / `iMouseButton` / `#iKeyboard` 状态。
//!
//! Winc 在 `winc/canvasFrame.events` 中按顺序给出自上一帧以来的输入：`down` / `move` / `up`
//! （坐标是画布左上角起算的逻辑像素）、`wheel` / `pinch`、`key` 与 `cancel`。

use serde_json::Value;

pub const KEYBOARD_ROWS: usize = 4;
pub const KEYBOARD_KEYS: usize = 256;

pub struct InputState {
    /// 归一化鼠标状态：xy 为当前指针位置（左下原点，y 向上，可超出 0..1），
    /// zw 为按下位置（按住时为正，松开后为负）。数值按渲染分辨率换算为像素。
    mouse: [f32; 4],
    left: bool,
    right: bool,
    /// `#iKeyboard` 纹理：行 0 按住、行 1 本帧按下、行 2 切换、行 3 本帧松开。
    keyboard: [[u8; KEYBOARD_KEYS]; KEYBOARD_ROWS],
    release_pending: [u8; KEYBOARD_KEYS],
    keyboard_dirty: bool,
}

impl InputState {
    pub fn new() -> Self {
        Self {
            mouse: [0.0; 4],
            left: false,
            right: false,
            keyboard: [[0; KEYBOARD_KEYS]; KEYBOARD_ROWS],
            release_pending: [0; KEYBOARD_KEYS],
            keyboard_dirty: true,
        }
    }

    /// 每帧开始：把上一帧按住的键转入「松开」行，清掉上一帧的按下状态。
    pub fn begin_frame(&mut self) {
        if self.release_pending.iter().any(|&value| value != 0) {
            self.keyboard[3] = self.release_pending;
            self.release_pending = [0; KEYBOARD_KEYS];
            self.keyboard_dirty = true;
        } else if self.keyboard[3].iter().any(|&value| value != 0) {
            self.keyboard[3] = [0; KEYBOARD_KEYS];
            self.keyboard_dirty = true;
        }
        if self.keyboard[1].iter().any(|&value| value != 0) {
            self.keyboard[1] = [0; KEYBOARD_KEYS];
            self.keyboard_dirty = true;
        }
    }

    /// 每帧结束：本帧按住的键在下一帧进入「松开」行。
    pub fn end_frame(&mut self) {
        let held = self.keyboard[0];
        self.release_pending = held;
        if held.iter().any(|&value| value != 0) {
            self.keyboard[0] = [0; KEYBOARD_KEYS];
            self.keyboard[1] = [0; KEYBOARD_KEYS];
            self.keyboard_dirty = true;
        }
    }

    /// 当前帧的 `iMouse`（像素坐标）与 `iMouseButton`（x 左键、y 右键，按下为 1）。
    pub fn frame_mouse(&self, width: u32, height: u32) -> ([f32; 4], [f32; 2]) {
        let w = width as f32;
        let h = height as f32;
        let mouse = [
            self.mouse[0] * w,
            self.mouse[1] * h,
            self.mouse[2] * w,
            self.mouse[3] * h,
        ];
        let button = [f32::from(u8::from(self.left)), f32::from(u8::from(self.right))];
        (mouse, button)
    }

    /// 键盘状态变化时返回最新四行（256×4，0 或 255），供上传纹理。
    pub fn take_keyboard(&mut self) -> Option<&[[u8; KEYBOARD_KEYS]; KEYBOARD_ROWS]> {
        if self.keyboard_dirty {
            self.keyboard_dirty = false;
            Some(&self.keyboard)
        } else {
            None
        }
    }

    /// 依次应用一帧携带的事件。`logical_width/height` 是画布的逻辑像素尺寸。
    pub fn apply_events(
        &mut self,
        events: &Value,
        logical_width: f32,
        logical_height: f32,
    ) {
        let Some(events) = events.as_array() else {
            return;
        };
        let position = |event: &Value| -> Option<(f32, f32)> {
            let x = event.get("x").and_then(Value::as_f64)?;
            let y = event.get("y").and_then(Value::as_f64)?;
            if logical_width <= 0.0 || logical_height <= 0.0 {
                return None;
            }
            Some((
                (x / f64::from(logical_width)) as f32,
                (1.0 - y / f64::from(logical_height)) as f32,
            ))
        };
        for event in events {
            let kind = event.get("type").and_then(Value::as_str).unwrap_or("");
            match kind {
                "down" => {
                    let button = event.get("button").and_then(Value::as_str).unwrap_or("");
                    let dragging = self.left || self.right;
                    match button {
                        "left" => self.left = true,
                        "right" => self.right = true,
                        _ => continue,
                    }
                    if let Some((u, v)) = position(event) {
                        self.mouse[0] = u;
                        self.mouse[1] = v;
                        if !dragging {
                            self.mouse[2] = u;
                            self.mouse[3] = v;
                        }
                    }
                }
                "move" => {
                    if (self.left || self.right)
                        && let Some((u, v)) = position(event)
                    {
                        self.mouse[0] = u;
                        self.mouse[1] = v;
                    }
                }
                "up" => {
                    let button = event.get("button").and_then(Value::as_str).unwrap_or("");
                    let dragging = self.left || self.right;
                    match button {
                        "left" => self.left = false,
                        "right" => self.right = false,
                        _ => continue,
                    }
                    if dragging && let Some((u, v)) = position(event) {
                        self.mouse[0] = u;
                        self.mouse[1] = v;
                    }
                    if dragging && !(self.left || self.right) {
                        self.mouse[2] = -self.mouse[2].abs();
                        self.mouse[3] = -self.mouse[3].abs();
                    }
                }
                "cancel" => {
                    if self.left || self.right {
                        self.left = false;
                        self.right = false;
                        self.mouse[2] = -self.mouse[2].abs();
                        self.mouse[3] = -self.mouse[3].abs();
                    }
                }
                "key" => {
                    let name = event.get("key").and_then(Value::as_str).unwrap_or("");
                    if let Some(code) = key_code(name) {
                        let code = code as usize;
                        self.keyboard[0][code] = 255;
                        self.keyboard[1][code] = 255;
                        self.keyboard[2][code] ^= 255;
                        self.keyboard_dirty = true;
                    }
                }
                // 滚轮与捏合暂不映射到 ShaderToy 内建量。
                _ => {}
            }
        }
    }
}

/// Winc 按键名（winit `Key` 的 Debug 名或单个字符）→ 浏览器 `keyCode`（与 ShaderToy `#iKeyboard` 一致）。
pub fn key_code(name: &str) -> Option<u8> {
    Some(match name {
        "Space" | " " => 32,
        "Enter" => 13,
        "Tab" => 9,
        "Backspace" => 8,
        "Escape" => 27,
        "PageUp" => 33,
        "PageDown" => 34,
        "End" => 35,
        "Home" => 36,
        "ArrowLeft" => 37,
        "ArrowUp" => 38,
        "ArrowRight" => 39,
        "ArrowDown" => 40,
        "Insert" => 45,
        "Delete" => 46,
        _ => {
            let mut chars = name.chars();
            let ch = chars.next()?;
            if chars.next().is_some() {
                return None;
            }
            match ch {
                'a'..='z' => ch as u8 - b'a' + b'A',
                'A'..='Z' | '0'..='9' => ch as u8,
                ';' | ':' => 186,
                '=' | '+' => 187,
                ',' | '<' => 188,
                '-' | '_' => 189,
                '.' | '>' => 190,
                '/' | '?' => 191,
                '`' | '~' => 192,
                '[' | '{' => 219,
                '\\' | '|' => 220,
                ']' | '}' => 221,
                '\'' | '"' => 222,
                '!' => 49,
                '@' => 50,
                '#' => 51,
                '$' => 52,
                '%' => 53,
                '^' => 54,
                '&' => 55,
                '*' => 56,
                '(' => 57,
                ')' => 48,
                _ => return None,
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn mouse_drag_sets_xy_and_signed_zw() {
        let mut input = InputState::new();
        input.apply_events(
            &json!([
                {"type": "down", "button": "left", "x": 50.0, "y": 30.0, "modifiers": []},
                {"type": "move", "x": 150.0, "y": 75.0, "buttons": ["left"], "modifiers": []}
            ]),
            200.0,
            150.0,
        );
        let (mouse, buttons) = input.frame_mouse(200, 150);
        assert!((mouse[0] - 150.0).abs() < 0.01);
        assert!((mouse[1] - 75.0).abs() < 0.01);
        assert!((mouse[2] - 50.0).abs() < 0.01);
        assert!((mouse[3] - 120.0).abs() < 0.01);
        assert_eq!(buttons, [1.0, 0.0]);

        input.apply_events(
            &json!([{"type": "up", "button": "left", "x": 150.0, "y": 75.0, "buttons": [], "modifiers": []}]),
            200.0,
            150.0,
        );
        let (mouse, buttons) = input.frame_mouse(200, 150);
        assert!((mouse[0] - 150.0).abs() < 0.01);
        assert!(mouse[2] < 0.0 && mouse[3] < 0.0);
        assert_eq!(buttons, [0.0, 0.0]);
    }

    #[test]
    fn move_without_button_does_not_update_mouse() {
        let mut input = InputState::new();
        input.apply_events(
            &json!([{"type": "move", "x": 100.0, "y": 75.0, "buttons": [], "modifiers": []}]),
            200.0,
            150.0,
        );
        assert_eq!(input.frame_mouse(200, 150).0, [0.0; 4]);
    }

    #[test]
    fn keyboard_presses_pulse_pressed_and_released_rows() {
        let mut input = InputState::new();
        let _ = input.take_keyboard();
        input.begin_frame();
        input.apply_events(
            &json!([{"type": "key", "key": "ArrowLeft", "modifiers": []}]),
            200.0,
            150.0,
        );
        let rows = input.take_keyboard().expect("dirty");
        assert_eq!(rows[0][37], 255);
        assert_eq!(rows[1][37], 255);
        assert_eq!(rows[2][37], 255);
        assert_eq!(rows[3][37], 0);
        assert!(input.take_keyboard().is_none());
        input.end_frame();

        input.begin_frame();
        let rows = input.take_keyboard().expect("dirty");
        assert_eq!(rows[0][37], 0);
        assert_eq!(rows[1][37], 0);
        assert_eq!(rows[2][37], 255);
        assert_eq!(rows[3][37], 255);
        input.end_frame();
    }

    #[test]
    fn maps_winc_key_names_to_key_codes() {
        assert_eq!(key_code("Space"), Some(32));
        assert_eq!(key_code("ArrowLeft"), Some(37));
        assert_eq!(key_code("a"), Some(65));
        assert_eq!(key_code("Z"), Some(90));
        assert_eq!(key_code(";"), Some(186));
        assert_eq!(key_code("!"), Some(49));
        assert_eq!(key_code("Unidentified"), None);
    }
}
