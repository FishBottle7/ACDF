//! Confirmation sheets. Each one is a short fact list plus two buttons; the old
//! versions stacked four full sentences and read like a licence agreement.

use eframe::egui;

use crate::app::App;
use crate::ui::shell;
use disk_watch_core::tr;

impl App {
    pub(crate) fn modals(&mut self, ctx: &egui::Context) {
        if self.ask_deploy_protect {
            shell::modal(
                ctx,
                "deploy",
                tr!("部署 Codex 防护", "Deploy Codex protection"),
                430.0,
                |ui| {
                    shell::modal_facts(
                        ui,
                        &[
                            (
                                tr!(
                                    "把 logs_*.sqlite 链到真内存盘",
                                    "Links logs_*.sqlite onto a real RAM disk"
                                ),
                                tr!(
                                    "state、goals、memories 数据库不受影响",
                                    "the state, goals and memories databases are untouched"
                                ),
                            ),
                            (
                                tr!(
                                    "未检测到工具时用 winget 安装 OSFMount",
                                    "Installs OSFMount via winget when no tool is found"
                                ),
                                tr!(
                                    "随后建立 ≥256 MB 内存盘，需要一次 UAC 确认",
                                    "then creates a ≥256 MB RAM disk, which needs one UAC prompt"
                                ),
                            ),
                            (
                                tr!("包装 codex 启动器", "Wraps the codex launcher"),
                                tr!(
                                    "每次启动前确保内存盘已就绪",
                                    "so the RAM disk is ready before every start"
                                ),
                            ),
                        ],
                    );
                    crate::ui::widgets::note(
                        ui,
                        crate::ui::widgets::Tone::Warn,
                        tr!(
                            "请先关闭所有 Codex 进程。失败不会被伪装成成功。",
                            "Close every Codex process first. A failure is never reported as success."
                        ),
                    );
                    let (cancel, confirm) = shell::modal_actions(
                        ui,
                        tr!("取消", "Cancel"),
                        tr!("开始部署", "Deploy"),
                        false,
                    );
                    if cancel {
                        self.ask_deploy_protect = false;
                        shell::modal_reset(ctx, "deploy");
                    }
                    if confirm {
                        self.ask_deploy_protect = false;
                        shell::modal_reset(ctx, "deploy");
                        self.start_protect_job(false);
                    }
                },
            );
        }

        if self.ask_undeploy_protect {
            shell::modal(
                ctx,
                "undeploy",
                tr!("撤销 Codex 防护", "Revert Codex protection"),
                410.0,
                |ui| {
                    shell::modal_facts(
                        ui,
                        &[
                            (
                                tr!("解除 logs 链接", "Removes the logs link"),
                                tr!("日志重新落回 SSD", "logs land on the SSD again"),
                            ),
                            (
                                tr!(
                                    "移除登录任务与 PATH 包装",
                                    "Removes the logon task and the PATH wrapper"
                                ),
                                tr!(
                                    "并尝试还原原有快捷方式",
                                    "and tries to restore the original shortcuts"
                                ),
                            ),
                        ],
                    );
                    let (cancel, confirm) = shell::modal_actions(
                        ui,
                        tr!("取消", "Cancel"),
                        tr!("确认撤销", "Revert"),
                        true,
                    );
                    if cancel {
                        self.ask_undeploy_protect = false;
                        shell::modal_reset(ctx, "undeploy");
                    }
                    if confirm {
                        self.ask_undeploy_protect = false;
                        shell::modal_reset(ctx, "undeploy");
                        self.start_protect_job(true);
                    }
                },
            );
        }

        if self.ask_dismount_ram {
            shell::modal(
                ctx,
                "dismount",
                tr!("卸下内存盘", "Dismount the RAM disk"),
                430.0,
                |ui| {
                    shell::modal_facts(
                        ui,
                        &[
                            (
                                tr!("立刻卸下 R: 内存盘", "Dismounts R: right now"),
                                tr!(
                                    "盘上数据会丢失 — RAM 盘是易失的",
                                    "everything on it is lost — a RAM disk is volatile"
                                ),
                            ),
                            (
                                tr!("软链接保持不变", "The symlink stays"),
                                tr!(
                                    "未执行「撤销」时链接会悬空，直到下次「重新部署」自动重建",
                                    "without Revert it dangles until the next Redeploy recreates the volume"
                                ),
                            ),
                            (
                                tr!("想让日志回到 SSD？", "Want the logs back on the SSD?"),
                                tr!(
                                    "请改用「撤销防护」而不是卸盘",
                                    "use Revert protection instead of dismounting"
                                ),
                            ),
                        ],
                    );
                    let (cancel, confirm) = shell::modal_actions(
                        ui,
                        tr!("取消", "Cancel"),
                        tr!("确认卸下", "Dismount"),
                        true,
                    );
                    if cancel {
                        self.ask_dismount_ram = false;
                        shell::modal_reset(ctx, "dismount");
                    }
                    if confirm {
                        self.ask_dismount_ram = false;
                        shell::modal_reset(ctx, "dismount");
                        self.start_dismount_job();
                    }
                },
            );
        }
    }
}
