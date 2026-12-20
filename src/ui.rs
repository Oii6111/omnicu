use crate::{Hud, Options, Shared};
use eframe::egui::{self, Align, Color32 as C, Frame, RichText as Text, Stroke, Ui, vec2};
use std::{
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError},
        System::Threading::CreateMutexW,
        UI::WindowsAndMessaging::{FindWindowW, SW_RESTORE, SetForegroundWindow, ShowWindow},
    },
    core::w,
};

const BG: C = C::from_rgb(14, 21, 29);
const SURFACE: C = C::from_rgb(23, 34, 46);
const TEXT: C = C::from_rgb(234, 242, 248);
const MUTED: C = C::from_rgb(158, 179, 197);
const MINT: C = C::from_rgb(97, 229, 188);
const BORDER: C = C::from_rgb(43, 61, 77);
const WARN: C = C::from_rgb(255, 191, 132);

fn panel() -> Frame {
    Frame::new()
        .inner_margin(15)
        .fill(SURFACE)
        .corner_radius(12)
        .stroke(Stroke::new(1.0f32, BORDER))
}
fn caption(ui: &mut Ui, t: impl Into<String>) {
    ui.label(Text::new(t).color(MUTED).size(13.));
}
fn init(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let windir = std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into());
    for file in ["msyh.ttc", "msyhbd.ttc", "simhei.ttf", "simsun.ttc"] {
        if let Ok(data) = std::fs::read(std::path::Path::new(&windir).join("Fonts").join(file)) {
            fonts
                .font_data
                .insert("chinese".into(), egui::FontData::from_owned(data).into());
            for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
                fonts
                    .families
                    .entry(family)
                    .or_default()
                    .push("chinese".into());
            }
            break;
        }
    }
    ctx.set_fonts(fonts);
    let mut v = egui::Visuals::dark();
    v.panel_fill = BG;
    v.window_fill = BG;
    v.override_text_color = Some(TEXT);
    v.selection.bg_fill = C::from_rgb(27, 104, 91);
    v.hyperlink_color = MINT;
    v.widgets.inactive.bg_fill = BORDER;
    v.widgets.hovered.bg_fill = C::from_rgb(51, 76, 92);
    ctx.set_visuals(v);
    ctx.style_mut(|s| {
        s.spacing.item_spacing = vec2(10., 9.);
        s.spacing.interact_size.y = 23.;
        s.text_styles
            .insert(egui::TextStyle::Body, egui::FontId::proportional(15.));
        s.text_styles
            .insert(egui::TextStyle::Button, egui::FontId::proportional(15.));
    });
}

#[derive(Default)]
struct Console {
    options: Options,
    session: Option<Arc<Shared>>,
    demo: bool,
    first_focus: bool,
    fields: [String; 2],
    compact: bool,
}

impl Console {
    fn start(&mut self, demo: bool) {
        let mut options = self.options;
        options.practice = demo;
        self.demo = demo;
        self.first_focus = demo;
        self.fields = Default::default();
        self.session = Some(Shared::start(options));
    }
    fn stop(&mut self) {
        if let Some(s) = &self.session {
            s.fail("已停止共享")
        }
        self.demo = false;
    }
    fn controls(&mut self, ui: &mut Ui, running: bool, busy: bool) {
        ui.horizontal(|ui| {
            if running {
                if ui
                    .add_sized(
                        [156., 40.],
                        egui::Button::new(Text::new("停止共享").color(BG).strong())
                            .fill(WARN)
                            .corner_radius(8),
                    )
                    .clicked()
                {
                    self.stop();
                }
                if !self.demo && ui.button("最小化").clicked() {
                    ui.ctx()
                        .send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                }
                ui.label(Text::new("F12  紧急停止").size(14.).color(WARN));
            } else {
                ui.add_enabled_ui(!busy, |ui| {
                    if ui
                        .add_sized(
                            [164., 42.],
                            egui::Button::new(
                                Text::new(if self.options.control {
                                    "开始免提控制"
                                } else {
                                    "开始只读观察"
                                })
                                .strong()
                                .color(BG),
                            )
                            .fill(MINT)
                            .corner_radius(8),
                        )
                        .clicked()
                    {
                        self.start(false)
                    }
                    if ui
                        .add_sized([105., 42.], egui::Button::new("先练习").corner_radius(8))
                        .clicked()
                    {
                        self.start(true)
                    }
                    if busy {
                        caption(ui, "正在关闭设备…")
                    }
                });
            }
        });
    }
    fn dashboard(&self, ui: &mut Ui, h: &Hud) {
        panel().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(Text::new("窗口记忆").strong().size(16.));
                caption(ui, format!("{} 个可见窗口", h.windows.len()));
                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                    caption(ui, "点击一行提高关注优先级")
                });
            });
            if h.windows.is_empty() {
                caption(ui, "开始共享后，这里会列出主屏识别到的可见窗口。")
            }
            if let Some(s) = &self.session {
                egui::ScrollArea::vertical()
                    .id_salt("windows")
                    .max_height(182.)
                    .show(ui, |ui| {
                        let pin = s.pinned.load(Ordering::Relaxed);
                        for w in &h.windows {
                            let source = h
                                .history
                                .iter()
                                .find(|v| v.0 == w.id)
                                .map(|v| v.1.as_str())
                                .unwrap_or("—");
                            let title = w.title.chars().take(28).collect::<String>();
                            let text = format!(
                                "#{}   {}{}    ·    {}   v{}",
                                w.id,
                                if w.front { "前台   " } else { "" },
                                title,
                                source,
                                w.revision
                            );
                            if ui
                                .add_sized(
                                    [ui.available_width(), 26.],
                                    egui::Button::new(Text::new(text).color(if pin == w.id {
                                        MINT
                                    } else {
                                        TEXT
                                    }))
                                    .selected(pin == w.id),
                                )
                                .clicked()
                            {
                                s.pinned
                                    .store(if pin == w.id { 0 } else { w.id }, Ordering::Relaxed);
                            }
                        }
                    });
            }
        });
        ui.add_space(2.);
        ui.columns(3, |cols| {
            for (col, (title, val)) in cols.iter_mut().zip([
                ("桌面更新", h.frames.to_string()),
                (
                    "已发图像",
                    format!("{} · {:.1} MB", h.pictures, h.bytes as f32 / 1_000_000.),
                ),
                (
                    "最近一次推理",
                    if h.last_ms == 0 {
                        "—".into()
                    } else {
                        format!("{} ms", h.last_ms)
                    },
                ),
            ]) {
                panel().show(col, |ui| {
                    ui.set_width(ui.available_width());
                    caption(ui, title);
                    ui.label(Text::new(val).size(17.).strong());
                });
            }
        });
        caption(
            ui,
            format!(
                "UI Automation {}   /   OCR {}   /   文字 {}   /   过滤 {}   /   推理 {}",
                if h.uia { "已连接" } else { "—" },
                if h.ocr { "可用" } else { "—" },
                h.texts,
                h.filtered,
                h.decisions
            ),
        );
    }
    fn practice(&mut self, ctx: &egui::Context) {
        ctx.show_viewport_immediate(
            egui::ViewportId::from_hash_of("practice"),
            egui::ViewportBuilder::default()
                .with_title("omnicu · 练习区")
                .with_position([40., 64.])
                .with_inner_size([440., 335.])
                .with_active(true),
            |ctx, _| {
                if ctx.input(|i| i.viewport().close_requested()) {
                    self.stop();
                    return;
                }
                egui::CentralPanel::default()
                    .frame(Frame::new().fill(BG).inner_margin(22))
                    .show(ctx, |ui| {
                        ui.label(Text::new("语音练习").color(MINT).size(21.).strong());
                        ui.label("试说“第一格输入苹果，按 Tab，再输入香蕉”");
                        for (i, text) in self.fields.iter_mut().enumerate() {
                            caption(ui, format!("输入框 {}", i + 1));
                            let r = ui.add_sized(
                                [ui.available_width(), 40.],
                                egui::TextEdit::singleline(text).font(egui::TextStyle::Heading),
                            );
                            if i == 0 && self.first_focus {
                                r.request_focus();
                                self.first_focus = false
                            }
                        }
                        if ui.button("清空并重新聚焦").clicked() {
                            self.fields = Default::default();
                            self.first_focus = true;
                        }
                    });
            },
        );
    }
}
impl Drop for Console {
    fn drop(&mut self) {
        self.stop()
    }
}
impl eframe::App for Console {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let running = self.session.as_ref().is_some_and(|s| s.running());
        let busy = self
            .session
            .as_ref()
            .is_some_and(|s| !s.ended.load(Ordering::Acquire));
        let h = self
            .session
            .as_ref()
            .map(|s| s.hud.lock().unwrap_or_else(|e| e.into_inner()).clone())
            .unwrap_or_default();
        if busy {
            ctx.request_repaint_after(Duration::from_millis(80));
        }
        let state = if !running {
            "未共享"
        } else if !h.net || !h.mic {
            "正在连接"
        } else if h.talking {
            "正在听"
        } else if self.demo {
            "练习模式"
        } else if self.options.control {
            "免提控制中"
        } else {
            "只读观察中"
        };
        egui::CentralPanel::default().frame(Frame::new().fill(BG).inner_margin(19)).show(ctx,|ui|{
            egui::ScrollArea::vertical().show(ui,|ui|{
                ui.horizontal(|ui|{
                    ui.label(Text::new("omnicu").size(28.).strong().color(MINT));
                    ui.with_layout(egui::Layout::right_to_left(Align::Center),|ui|{
                        ui.label(Text::new(state).color(if running{MINT}else{MUTED}).strong());
                        let (r,_)=ui.allocate_exact_size(vec2(10.,10.),egui::Sense::hover());
                        ui.painter().circle_filled(r.center(),4.,if running{MINT}else{MUTED});
                    });
                });
                panel().show(ui,|ui|{
                    ui.set_width(ui.available_width());
                    let msg=if h.message.is_empty(){"一次开启，直接说话"}else{&h.message};
                    ui.label(Text::new(msg).size(18.).strong());
                    if running{
                        ui.add(egui::ProgressBar::new(h.level).fill(MINT).desired_height(4.).animate(false));
                        if !h.user.is_empty(){ui.label(format!("你    {}",h.user));}
                        if !h.assistant.is_empty(){ui.label(format!("助手    {}",h.assistant));}
                        caption(ui,if h.action.is_empty(){"开口时继续操作，说完后再判断是否调整。"}else{&h.action});
                    }else{
                        caption(ui,"说话时原任务继续执行。说完后，助手可继续、更正或停止。");
                        caption(ui,"需要立即接管时按 F12。语音叫停有处理延迟。");
                    }
                });
                if !running{
                    panel().show(ui,|ui|{
                        ui.set_width(ui.available_width());
                        ui.label(Text::new("共享与操作").strong());
                        ui.checkbox(&mut self.options.proactive,"主动观察主屏变化");
                        caption(ui,"开启后即使没有说话，也会把有意义的变化发给千问判断。");
                        ui.checkbox(&mut self.options.text_first,"文字优先，能提取文字时省略局部图");
                        ui.checkbox(&mut self.options.control,"按语音自动执行普通鼠标、键盘和窗口切换");
                        ui.horizontal(|ui|{
                            caption(ui,"后台变化合并间隔");
                            ui.add(egui::Slider::new(&mut self.options.interval_ms,350..=2200).suffix(" ms"));
                        });
                    });
                    ui.label(Text::new("开启后，语音、窗口信息和主屏可见内容将发往千问北京节点并计费。先隐藏密钥和隐私内容。练习模式仅共享练习区。").color(WARN).size(14.));
                }
                self.controls(ui,running,busy);
                if running{
                    ui.checkbox(&mut self.compact,"收起窗口详情");
                    if !self.compact{self.dashboard(ui,&h);}
                }else{caption(ui,"Windows   /   DXGI   /   Qwen Omni Realtime");}
            });
        });
        if self.demo && running {
            self.practice(ctx)
        }
    }
}

pub fn run() -> eframe::Result<()> {
    let lock = unsafe { CreateMutexW(None, false, w!("Local\\omnicu.Native.Session")) };
    if let Ok(h) = lock
        && unsafe { GetLastError() } == ERROR_ALREADY_EXISTS
    {
        unsafe {
            if let Ok(window) = FindWindowW(None, w!("omnicu")) {
                let _ = ShowWindow(window, SW_RESTORE);
                let _ = SetForegroundWindow(window);
            }
            let _ = CloseHandle(h);
        }
        return Ok(());
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("omnicu")
            .with_inner_size([570., 650.])
            .with_min_inner_size([425., 420.]),
        ..Default::default()
    };
    let result = eframe::run_native(
        "omnicu",
        options,
        Box::new(|cc| {
            init(&cc.egui_ctx);
            Ok(Box::<Console>::default())
        }),
    );
    if let Ok(h) = lock {
        unsafe {
            let _ = CloseHandle(h);
        }
    }
    result
}
