//! A deliberately narrow input surface: no arbitrary VK values, process
//! launch, shell commands, scripts or clipboard access.
use crate::{
    Shared,
    layout::{self, Window},
    reading::{Apartment, Reader, secret},
};
use anyhow::{Result, anyhow, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::POINT,
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

pub fn tool() -> Value {
    json!({"type":"function","name":"desktop","description":"完成一个动作，再结合画面继续。只操作用户明确授权的可见窗口。",
    "parameters":{"type":"object","properties":{
        "action":{"type":"string","enum":["move","click","double_click","scroll_up","scroll_down","focus","type","key","observe","recall","wait","watch","finish","stop"]},
        "window":{"type":"integer","description":"画面清单的窗口 id。鼠标坐标相对该窗口完整 bounds。0 表示主屏的全局坐标；按键时 0 表示当前前台。"},
        "x":{"type":"integer","description":"bounds 内的相对横坐标，左 0 右 1000"},
        "y":{"type":"integer","description":"bounds 内的相对纵坐标，上 0 下 1000"},
        "text":{"type":"string","description":"输入文字或键名 tab,escape,space,backspace,left,right,up,down,home,end,select_all,copy,undo,find。watch 时写明等待条件，finish 或 stop 时给一句反馈。"},
        "seconds":{"type":"integer","description":"wait 等待秒数；watch 持续关注至指定秒数，最长 1800 秒"},
        "sensitive":{"type":"boolean","description":"发送、提交、付款、删除、授权、密码、代码或命令执行等敏感操作必须标 true"}
    },"required":["action","window","sensitive"]}})
}

#[derive(Debug, Clone, Deserialize)]
pub struct Action {
    pub action: String,
    #[serde(default)]
    pub window: u32,
    pub x: Option<u16>,
    pub y: Option<u16>,
    #[serde(default)]
    pub text: String,
    pub seconds: Option<u64>,
    pub sensitive: bool,
}

pub fn emergency() -> bool {
    unsafe { GetAsyncKeyState(VK_F12.0.into()) < 0 }
}
pub fn stamp() -> Result<u32> {
    let mut info = LASTINPUTINFO {
        cbSize: size_of::<LASTINPUTINFO>() as u32,
        ..Default::default()
    };
    ensure!(
        unsafe { GetLastInputInfo(&mut info) }.as_bool(),
        "无法判断手动接管"
    );
    Ok(info.dwTime)
}
fn keyboard(key: VIRTUAL_KEY, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: key,
                wScan: scan,
                dwFlags: flags,
                ..Default::default()
            },
        },
    }
}
fn mouse(flags: MOUSE_EVENT_FLAGS, data: i32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dwFlags: flags,
                mouseData: data as u32,
                ..Default::default()
            },
        },
    }
}
fn key_pair(vk: VIRTUAL_KEY) -> [INPUT; 2] {
    [
        keyboard(vk, 0, KEYBD_EVENT_FLAGS(0)),
        keyboard(vk, 0, KEYEVENTF_KEYUP),
    ]
}
fn keystrokes(a: &Action) -> Result<Vec<INPUT>> {
    let mut v = Vec::new();
    if a.action == "type" {
        ensure!(
            !a.text.is_empty()
                && a.text.len() <= 1200
                && !a.text.chars().any(char::is_control)
                && !secret(&a.text),
            "不允许输入此内容"
        );
        for u in a.text.encode_utf16() {
            v.push(keyboard(VIRTUAL_KEY(0), u, KEYEVENTF_UNICODE));
            v.push(keyboard(
                VIRTUAL_KEY(0),
                u,
                KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
            ))
        }
    } else {
        let key = match a.text.as_str() {
            "tab" => VK_TAB,
            "escape" => VK_ESCAPE,
            "space" => VK_SPACE,
            "backspace" => VK_BACK,
            "left" => VK_LEFT,
            "right" => VK_RIGHT,
            "up" => VK_UP,
            "down" => VK_DOWN,
            "home" => VK_HOME,
            "end" => VK_END,
            "select_all" => VK_A,
            "copy" => VK_C,
            "undo" => VK_Z,
            "find" => VK_F,
            _ => bail!("按键不在允许清单"),
        };
        let ctrl = matches!(key, VK_A | VK_C | VK_Z | VK_F);
        if ctrl {
            v.push(keyboard(VK_CONTROL, 0, KEYBD_EVENT_FLAGS(0)))
        }
        v.extend(key_pair(key));
        if ctrl {
            v.push(keyboard(VK_CONTROL, 0, KEYEVENTF_KEYUP))
        }
    }
    Ok(v)
}
fn protected_label(s: &str) -> bool {
    let s = s.trim().to_lowercase();
    [
        "发送",
        "购买",
        "支付",
        "付款",
        "转账",
        "删除",
        "授权",
        "发布",
        "提交",
        "确认订单",
        "send",
        "delete",
        "pay now",
        "submit",
        "buy now",
        "publish",
    ]
    .iter()
    .any(|v| s.starts_with(v))
}

pub struct Job {
    pub seen: Instant,
    pub generation: u64,
    pub id: String,
    pub action: Action,
    pub stamp: u32,
    pub focus: isize,
}
pub struct Receipt {
    pub window: u32,
    pub generation: u64,
    pub id: String,
    pub since: Instant,
    pub result: Result<(u32, u32)>,
}

fn validate(live: &Shared, job: &Job) -> Result<()> {
    ensure!(
        live.options.control && live.running() && !emergency(),
        "已停止控制"
    );
    ensure!(
        live.generation.load(Ordering::Acquire) == job.generation,
        "已有补充语音，本步未执行"
    );
    ensure!(
        stamp()? == job.stamp && layout::foreground() == job.focus,
        "已手动接管或焦点改变"
    );
    ensure!(
        ![
            VK_CONTROL, VK_SHIFT, VK_MENU, VK_LWIN, VK_RWIN, VK_LBUTTON, VK_RBUTTON
        ]
        .into_iter()
        .any(|k| unsafe { GetAsyncKeyState(k.0 as i32) < 0 }),
        "检测到手动输入"
    );
    Ok(())
}
fn check_window(w: &Window) -> Result<()> {
    let hwnd = layout::handle(w.hwnd);
    ensure!(
        w.pid == layout::pid(hwnd)
            && !layout::restricted(hwnd)
            && unsafe { IsWindowVisible(hwnd).as_bool() },
        "窗口不可操作"
    );
    Ok(())
}

fn act(live: &Shared, job: &Job, reader: &Reader) -> Result<(u32, u32)> {
    let a = &job.action;
    ensure!(!a.sensitive, "敏感操作请手动完成");
    validate(live, job)?;
    let (windows, display) = {
        let hud = live.hud.lock().unwrap();
        (hud.windows.clone(), hud.size)
    };
    let front = || windows.iter().find(|w| w.hwnd == job.focus);
    let explicit = windows.iter().find(|w| w.id == a.window);
    if a.window != 0 {
        ensure!(explicit.is_some(), "目标窗口已不可见")
    }
    let w = if a.window == 0 { front() } else { explicit };
    let mut inputs = Vec::new();
    let id;
    match a.action.as_str() {
        "focus" => {
            let w = explicit.ok_or_else(|| anyhow!("需指定有效窗口"))?;
            check_window(w)?;
            validate(live, job)?;
            let ok = unsafe { SetForegroundWindow(layout::handle(w.hwnd)) };
            ensure!(
                ok.as_bool() || layout::foreground() == w.hwnd,
                "Windows 未允许切换前台"
            );
            id = w.id;
        }
        "type" | "key" => {
            let w = w.ok_or_else(|| anyhow!("请先激活目标窗口"))?;
            check_window(w)?;
            ensure!(w.hwnd == layout::foreground(), "键盘目标已失焦");
            let mut focus = GUITHREADINFO {
                cbSize: size_of::<GUITHREADINFO>() as u32,
                ..Default::default()
            };
            unsafe { GetGUIThreadInfo(0, &mut focus)? }
            let password = layout::class(focus.hwndFocus)
                .to_lowercase()
                .contains("edit")
                && unsafe { GetWindowLongW(focus.hwndFocus, GWL_STYLE) } & 0x20 != 0;
            ensure!(!password && !reader.focused_password(), "密码框不可操作");
            inputs = keystrokes(a)?;
            id = w.id;
        }
        "move" | "click" | "double_click" | "scroll_up" | "scroll_down" => {
            let bounds = explicit.map_or(display, |w| w.bounds);
            let (x, y) = match (a.x, a.y) {
                (Some(x), Some(y)) => bounds.normalized(x, y).ok_or_else(|| anyhow!("无效坐标"))?,
                (None, None) if a.action.starts_with("scroll") => {
                    let mut p = POINT::default();
                    unsafe { GetCursorPos(&mut p)? };
                    (p.x, p.y)
                }
                _ => bail!("缺少鼠标坐标"),
            };
            let top = || unsafe { GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT) };
            let actual = top();
            let w = windows
                .iter()
                .find(|w| w.hwnd == actual.0 as isize)
                .ok_or_else(|| anyhow!("位置被遮挡或不可操作"))?;
            ensure!(
                a.window == 0 || a.window == w.id,
                "点击位置已被其他窗口遮挡"
            );
            ensure!(
                w.visible.iter().any(|a| a.contains(x, y))
                    && layout::bounds(actual).and_then(|r| display.intersect(r)) == Some(w.bounds),
                "窗口位置已改变"
            );
            check_window(w)?;
            id = w.id;
            if a.action.contains("click") {
                let target = reader.at(x, y);
                let changed = live
                    .damage
                    .lock()
                    .unwrap()
                    .iter()
                    .rev()
                    .take_while(|(t, _)| *t > job.seen)
                    .any(|(_, r)| r.pad(4).contains(x, y));
                ensure!(!changed, "点击位置在推理期间发生变化");
                ensure!(
                    !target.protected && !protected_label(&target.text),
                    "此控件需要手动操作"
                );
                inputs.extend([mouse(MOUSEEVENTF_LEFTDOWN, 0), mouse(MOUSEEVENTF_LEFTUP, 0)]);
                if a.action == "double_click" {
                    inputs.extend_from_within(..);
                }
            } else if a.action.starts_with("scroll") {
                inputs.push(mouse(
                    MOUSEEVENTF_WHEEL,
                    if a.action == "scroll_up" { 360 } else { -360 },
                ));
            }
            validate(live, job)?;
            ensure!(top() == actual, "目标已变化");
            unsafe { SetCursorPos(x, y)? }
            let mut now = POINT::default();
            unsafe { GetCursorPos(&mut now)? }
            ensure!(now.x == x && now.y == y && top() == actual, "鼠标已被接管");
        }
        _ => bail!("未知工具动作"),
    }
    if !inputs.is_empty() {
        if matches!(a.action.as_str(), "type" | "key") {
            validate(live, job)?
        }
        ensure!(
            live.running()
                && !emergency()
                && job.generation == live.generation.load(Ordering::Acquire),
            "已暂停"
        );
        let written = unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) };
        ensure!(written == inputs.len() as u32, "操作系统拒绝了输入");
    }
    Ok((id, stamp()?))
}
pub fn run(
    live: Arc<Shared>,
    rx: crossbeam_channel::Receiver<Job>,
    tx: tokio::sync::mpsc::Sender<Receipt>,
) -> Result<()> {
    let _apartment = Apartment::open()?;
    let reader = Reader::new(false);
    while live.running() {
        if let Ok(job) = rx.recv_timeout(Duration::from_millis(50)) {
            let since = Instant::now();
            let result = act(&live, &job, &reader);
            let receipt = Receipt {
                window: job.action.window,
                generation: job.generation,
                id: job.id,
                since,
                result,
            };
            if tx.try_send(receipt).is_err() {
                break;
            }
        }
    }
    Ok(())
}
