//! Confirmation sheets. Each one is a short fact list plus two buttons; the old
//! versions stacked four full sentences and read like a licence agreement.

use eframe::egui;

use crate::app::App;
use crate::ui::shell;

impl App {
    pub(crate) fn modals(&mut self, ctx: &egui::Context) {
        if self.ask_deploy_protect {
            shell::modal(ctx, "deploy", "部署 Codex 防护", 430.0, |ui| {
                shell::modal_facts(
                    ui,
                    &[
                        (
                            "把 logs_*.sqlite 链到真内存盘",
                            "state、goals、memories 数据库不受影响",
                        ),
                        (
                            "未检测到工具时用 winget 安装 OSFMount",
                            "随后建立 ≥256 MB 内存盘，需要一次 UAC 确认",
                        ),
                        ("包装 codex 启动器", "每次启动前确保内存盘已就绪"),
                    ],
                );
                crate::ui::widgets::note(
                    ui,
                    crate::ui::widgets::Tone::Warn,
                    "请先关闭所有 Codex 进程。失败不会被伪装成成功。",
                );
                let (cancel, confirm) = shell::modal_actions(ui, "取消", "开始部署", false);
                if cancel {
                    self.ask_deploy_protect = false;
                    shell::modal_reset(ctx, "deploy");
                }
                if confirm {
                    self.ask_deploy_protect = false;
                    shell::modal_reset(ctx, "deploy");
                    self.start_protect_job(false);
                }
            });
        }

        if self.ask_undeploy_protect {
            shell::modal(ctx, "undeploy", "撤销 Codex 防护", 410.0, |ui| {
                shell::modal_facts(
                    ui,
                    &[
                        ("解除 logs 链接", "日志重新落回 SSD"),
                        ("移除登录任务与 PATH 包装", "并尝试还原原有快捷方式"),
                    ],
                );
                let (cancel, confirm) = shell::modal_actions(ui, "取消", "确认撤销", true);
                if cancel {
                    self.ask_undeploy_protect = false;
                    shell::modal_reset(ctx, "undeploy");
                }
                if confirm {
                    self.ask_undeploy_protect = false;
                    shell::modal_reset(ctx, "undeploy");
                    self.start_protect_job(true);
                }
            });
        }

        if self.ask_dismount_ram {
            shell::modal(ctx, "dismount", "卸下内存盘", 430.0, |ui| {
                shell::modal_facts(
                    ui,
                    &[
                        ("立刻卸下 R: 内存盘", "盘上数据会丢失 — RAM 盘是易失的"),
                        (
                            "软链接保持不变",
                            "未执行「撤销」时链接会悬空，直到下次「重新部署」自动重建",
                        ),
                        ("想让日志回到 SSD？", "请改用「撤销防护」而不是卸盘"),
                    ],
                );
                let (cancel, confirm) = shell::modal_actions(ui, "取消", "确认卸下", true);
                if cancel {
                    self.ask_dismount_ram = false;
                    shell::modal_reset(ctx, "dismount");
                }
                if confirm {
                    self.ask_dismount_ram = false;
                    shell::modal_reset(ctx, "dismount");
                    self.start_dismount_job();
                }
            });
        }
    }
}
