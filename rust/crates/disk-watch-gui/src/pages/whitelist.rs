//! Whitelist: process names whose alerts are suppressed.

use eframe::egui::{self, Align2, CornerRadius, FontId, RichText, Sense, Ui, Vec2};

use crate::app::App;
use crate::ipc::rpc;
use crate::theme::{self as t, motion, size};
use crate::ui::shell;
use crate::ui::widgets::{self, Btn, Tone};
use disk_watch_core::Request;

impl App {
    pub(crate) fn page_whitelist(&mut self, ui: &mut Ui) {
        let (title, sub) = crate::app::Tab::Whitelist.heading();
        let mut sync = false;
        shell::page_header(ui, title, sub, |ui| {
            if widgets::button(ui, "同步", Btn::Secondary)
                .on_hover_text(
                    "让 daemon 重新读取 whitelist.txt，用于在外部编辑该文件之后立即生效。",
                )
                .clicked()
            {
                sync = true;
            }
        });
        if sync {
            let _ = rpc(Request::ReloadWhitelist);
            self.force_status_refresh();
            self.say_ok("已请求 daemon 重载白名单");
        }

        let mut add = false;
        widgets::card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                let field_w = (ui.available_width() - 110.0).clamp(160.0, 380.0);
                let resp = ui.add_sized(
                    [field_w, 32.0],
                    egui::TextEdit::singleline(&mut self.wl_input)
                        .hint_text("进程名，例如 chrome.exe")
                        .margin(egui::Margin::symmetric(10, 7)),
                );
                if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    add = true;
                }
                if widgets::button_sized(ui, "添加", Btn::Primary, 84.0).clicked() {
                    add = true;
                }
            });
        });
        if add && !self.wl_input.trim().is_empty() {
            let n = self.wl_input.trim().to_string();
            match rpc(Request::WhitelistAdd { name: n.clone() }) {
                Ok(r) if r.ok => {
                    self.say_ok(format!("已添加 {n}"));
                    self.wl_input.clear();
                    self.force_status_refresh();
                }
                Ok(r) => self.say_err(r.error.unwrap_or_else(|| "添加失败".into())),
                Err(e) => self.say_err(e),
            }
        }

        ui.add_space(12.0);

        let names = self
            .status
            .as_ref()
            .map(|s| s.whitelist.clone())
            .unwrap_or_default();

        let mut remove: Option<String> = None;
        widgets::card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            widgets::section_with(ui, "已加白进程", "", "", |ui| {
                if !names.is_empty() {
                    widgets::pill(ui, &format!("{} 项", names.len()), Tone::Neutral);
                }
            });
            if names.is_empty() {
                widgets::empty_state(
                    ui,
                    "白名单为空",
                    "加白后该进程仍会被采集和排行，只是不再弹出通知",
                    180.0,
                );
                return;
            }
            for (i, n) in names.iter().enumerate() {
                // The remove action only materialises on hover, so a long list
                // stays a calm column of names.
                let full = ui.available_width();
                let (rect, resp) = ui.allocate_exact_size(Vec2::new(full, 34.0), Sense::hover());
                let hov = ui
                    .ctx()
                    .animate_bool_with_time(resp.id, resp.hovered(), motion::FAST);
                if hov > 0.01 {
                    ui.painter().rect_filled(
                        rect,
                        CornerRadius::same(6),
                        t::HOVER_WASH.gamma_multiply(hov),
                    );
                }
                ui.painter().text(
                    egui::pos2(rect.left() + 8.0, rect.center().y),
                    Align2::LEFT_CENTER,
                    format!("{:>2}", i + 1),
                    FontId::monospace(size::MICRO),
                    t::INK_4,
                );
                ui.painter().text(
                    egui::pos2(rect.left() + 34.0, rect.center().y),
                    Align2::LEFT_CENTER,
                    n,
                    FontId::proportional(size::BODY),
                    t::INK,
                );

                let btn_rect = egui::Rect::from_min_size(
                    egui::pos2(rect.right() - 62.0, rect.center().y - 12.0),
                    Vec2::new(58.0, 24.0),
                );
                let btn = ui.interact(btn_rect, resp.id.with("rm"), Sense::click());
                let bh =
                    ui.ctx()
                        .animate_bool_with_time(btn.id.with("h"), btn.hovered(), motion::FAST);
                let alpha = hov.max(bh);
                if alpha > 0.01 {
                    ui.painter().rect(
                        btn_rect,
                        CornerRadius::same(6),
                        t::wash(t::DANGER, 0.08 * alpha),
                        egui::Stroke::new(1.0, t::wash(t::DANGER, 0.35 * alpha)),
                        egui::StrokeKind::Inside,
                    );
                    ui.painter().text(
                        btn_rect.center(),
                        Align2::CENTER_CENTER,
                        "移除",
                        FontId::proportional(size::MICRO),
                        t::DANGER.gamma_multiply(alpha),
                    );
                }
                if btn.clicked() {
                    remove = Some(n.clone());
                }
            }
        });

        if let Some(n) = remove {
            match rpc(Request::WhitelistRemove { name: n.clone() }) {
                Ok(r) if r.ok => {
                    self.say_ok(format!("已移除 {n}"));
                    self.force_status_refresh();
                }
                Ok(r) => self.say_err(r.error.unwrap_or_else(|| "移除失败".into())),
                Err(e) => self.say_err(e),
            }
        }

        ui.add_space(12.0);
        ui.add(egui::Label::new(
            RichText::new("白名单只抑制通知，不影响采样、图表和累计排行。")
                .size(size::MICRO)
                .color(t::INK_4),
        ));
    }
}
