//! Minimalist Tailscale LAN P2P sync settings panel inside `PrefsTab::Sync`.
use super::*;
use gpui_kit::{Div, FontWeight, Role, SharedString, prelude::*, px};
use sanxiu_sync::DEFAULT_PORT;

impl WriterWorkspace {
    pub(crate) fn sync_panel(&self, _narrow: bool, cx: &Context<Self>) -> Div {
        let theme = self.theme();
        let fg = theme.fg_primary;
        let muted = theme.fg_muted;
        let hairline = theme.hairline;
        let btn_bg = theme.bg_button;
        let card_bg = theme.bg_toolbar;
        let accent = theme.accent;
        let accent_ink = theme.accent_ink;
        let s = &self.sync;
        let zh = self.ui.chinese;

        let listen_badge = match s.server_port() {
            Some(port) => {
                if zh {
                    format!("本机监听中 · 0.0.0.0:{port}")
                } else {
                    format!("Listening · 0.0.0.0:{port}")
                }
            }
            None => {
                if zh {
                    "监听未启动".into()
                } else {
                    "Listener stopped".into()
                }
            }
        };

        let mut root = div().flex().flex_col().gap(px(12.0)).w_full();

        // 1. Header + Status + Sync Now
        root = root.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(fg)
                                .child(self.ui.text(
                                    "Tailscale LAN P2P Sync",
                                    "Tailscale 局域网直连同步",
                                )),
                        )
                        .child(div().text_xs().text_color(muted).child(listen_badge)),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .id("p2p-toggle-auto")
                                .role(Role::Button)
                                .px(px(10.0))
                                .py(px(4.0))
                                .rounded(px(5.0))
                                .bg(if s.config.auto_sync { accent } else { btn_bg })
                                .text_color(if s.config.auto_sync { accent_ink } else { fg })
                                .text_xs()
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_p2p_auto_sync(cx);
                                }))
                                .child(if s.config.auto_sync {
                                    self.ui.text("Auto Sync: On", "自动同步：开")
                                } else {
                                    self.ui.text("Auto Sync: Off", "自动同步：关")
                                }),
                        )
                        .child(
                            div()
                                .id("p2p-sync-now")
                                .role(Role::Button)
                                .px(px(12.0))
                                .py(px(4.0))
                                .rounded(px(5.0))
                                .bg(accent)
                                .text_color(accent_ink)
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _, w, cx| {
                                    cx.stop_propagation();
                                    this.after_save(w, cx, |s, _, cx| {
                                        s.trigger_p2p_sync(true, cx);
                                    });
                                }))
                                .child(if s.busy {
                                    self.ui.text("Syncing…", "同步中…")
                                } else {
                                    self.ui.text("Sync Now", "立即同步")
                                }),
                        ),
                ),
        );

        if !s.message.is_empty() {
            root = root.child(
                div()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .bg(card_bg)
                    .border_1()
                    .border_color(if s.warning { theme.danger } else { hairline })
                    .text_xs()
                    .text_color(if s.warning { theme.danger } else { fg })
                    .child(s.message.clone()),
            );
        }

        // 2. Device Identity & Pairing Token Card
        root = root.child(
            div()
                .p(px(10.0))
                .rounded(px(8.0))
                .bg(card_bg)
                .border_1()
                .border_color(hairline)
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(fg)
                        .child(self.ui.text(
                            "This Device & Pairing Token (set the same token on all your devices)",
                            "本机身份与配对口令（在你的几台个人电脑上填入相同口令即可直连）",
                        )),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_1()
                                .child(Input::new(&s.device_name_input)),
                        )
                        .child(
                            div()
                                .w(px(90.0))
                                .child(Input::new(&s.port_input)),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(div().flex_1().child(Input::new(&s.token_input)))
                        .child(
                            div()
                                .id("p2p-regen-token")
                                .role(Role::Button)
                                .px(px(8.0))
                                .py(px(4.0))
                                .rounded(px(5.0))
                                .bg(btn_bg)
                                .text_xs()
                                .text_color(fg)
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _, w, cx| {
                                    cx.stop_propagation();
                                    this.regenerate_p2p_token(w, cx);
                                }))
                                .child(self.ui.text("New Token", "换口令")),
                        )
                        .child(
                            div()
                                .id("p2p-save-settings")
                                .role(Role::Button)
                                .px(px(10.0))
                                .py(px(4.0))
                                .rounded(px(5.0))
                                .bg(accent)
                                .text_xs()
                                .text_color(accent_ink)
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _, w, cx| {
                                    cx.stop_propagation();
                                    this.save_p2p_settings(w, cx);
                                }))
                                .child(self.ui.text("Save", "保存")),
                        ),
                ),
        );

        // 3. Paired Peers List + Manual Add
        let mut peers_box = div()
            .p(px(10.0))
            .rounded(px(8.0))
            .bg(card_bg)
            .border_1()
            .border_color(hairline)
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(fg)
                    .child(self.ui.text("Paired Devices", "已配对设备")),
            );

        if s.config.peers.is_empty() {
            peers_box = peers_box.child(
                div().text_xs().text_color(muted).child(self.ui.text(
                    "No peers yet. Add a Tailscale device below or enter host:port.",
                    "暂无已配对设备。可从下方 Tailscale 列表一键添加，或手动输入主机名 / IP。",
                )),
            );
        } else {
            for (idx, peer) in s.config.peers.iter().enumerate() {
                let last_label = if peer.last_sync_ms > 0 {
                    crate::history::timestamp((peer.last_sync_ms / 1000) as i64)
                } else if zh {
                    "尚未同步".into()
                } else {
                    "Never synced".into()
                };
                peers_box = peers_box.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .px(px(8.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(hairline)
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(fg)
                                        .child(peer.name.clone()),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(muted)
                                        .child(format!("{} · {}", peer.address, last_label)),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .id(SharedString::from(format!("p2p-peer-toggle-{idx}")))
                                        .role(Role::Button)
                                        .px(px(8.0))
                                        .py(px(3.0))
                                        .rounded(px(4.0))
                                        .bg(if peer.enabled { accent } else { btn_bg })
                                        .text_color(if peer.enabled { accent_ink } else { fg })
                                        .text_xs()
                                        .cursor_pointer()
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.toggle_p2p_peer(idx, cx);
                                        }))
                                        .child(if peer.enabled {
                                            self.ui.text("On", "启用")
                                        } else {
                                            self.ui.text("Off", "停用")
                                        }),
                                )
                                .child(
                                    div()
                                        .id(SharedString::from(format!("p2p-peer-del-{idx}")))
                                        .role(Role::Button)
                                        .px(px(8.0))
                                        .py(px(3.0))
                                        .rounded(px(4.0))
                                        .bg(btn_bg)
                                        .text_color(theme.danger)
                                        .text_xs()
                                        .cursor_pointer()
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.remove_p2p_peer(idx, cx);
                                        }))
                                        .child(self.ui.text("Remove", "移除")),
                                ),
                        ),
                );
            }
        }

        // Manual peer input row
        peers_box = peers_box.child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(div().flex_1().child(Input::new(&s.peer_addr_input)))
                .child(div().w(px(120.0)).child(Input::new(&s.peer_name_input)))
                .child(
                    div()
                        .id("p2p-add-peer")
                        .role(Role::Button)
                        .px(px(10.0))
                        .py(px(4.0))
                        .rounded(px(5.0))
                        .bg(btn_bg)
                        .text_xs()
                        .text_color(fg)
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, w, cx| {
                            cx.stop_propagation();
                            let addr = this.sync.peer_addr_input.read(cx).value().to_string();
                            let name = this.sync.peer_name_input.read(cx).value().to_string();
                            this.add_p2p_peer(addr, name, w, cx);
                        }))
                        .child(self.ui.text("Add", "添加")),
                ),
        );
        root = root.child(peers_box);

        // 4. Tailscale Auto-Discovery
        let mut ts_box = div()
            .p(px(10.0))
            .rounded(px(8.0))
            .bg(card_bg)
            .border_1()
            .border_color(hairline)
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(fg)
                            .child(self.ui.text(
                                "Tailscale LAN Discovery",
                                "Tailscale 局域网设备发现",
                            )),
                    )
                    .child(
                        div()
                            .id("p2p-scan-tailscale")
                            .role(Role::Button)
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(4.0))
                            .bg(btn_bg)
                            .text_xs()
                            .text_color(fg)
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.refresh_tailscale_discovery(cx);
                            }))
                            .child(if s.discovering {
                                self.ui.text("Scanning…", "扫描中…")
                            } else {
                                self.ui.text("Scan", "刷新扫描")
                            }),
                    ),
            );

        if s.discovered.is_empty() {
            ts_box = ts_box.child(div().text_xs().text_color(muted).child(self.ui.text(
                "No Tailscale peers detected (or `tailscale` CLI not installed).",
                "未发现 Tailscale 设备（或本机未运行 tailscale CLI）。",
            )));
        } else {
            for (idx, ts) in s.discovered.iter().enumerate() {
                let target_host = if !ts.ip.is_empty() {
                    format!("{}:{DEFAULT_PORT}", ts.ip)
                } else {
                    format!("{}:{DEFAULT_PORT}", ts.dns_name)
                };
                let label = if ts.hostname.is_empty() {
                    ts.dns_name.clone()
                } else {
                    ts.hostname.clone()
                };
                let already = s
                    .config
                    .peers
                    .iter()
                    .any(|p| p.address == target_host);
                let add_addr = target_host.clone();
                let add_name = label.clone();

                ts_box = ts_box.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(px(5.0))
                        .border_1()
                        .border_color(hairline)
                        .child(
                            div()
                                .text_xs()
                                .text_color(fg)
                                .child(format!(
                                    "{} {} · {} ({})",
                                    if ts.online { "●" } else { "○" },
                                    label,
                                    ts.ip,
                                    ts.os
                                )),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("p2p-ts-add-{idx}")))
                                .role(Role::Button)
                                .px(px(8.0))
                                .py(px(2.0))
                                .rounded(px(4.0))
                                .bg(if already { card_bg } else { btn_bg })
                                .text_xs()
                                .text_color(if already { muted } else { fg })
                                .cursor_pointer()
                                .when(!already, |el| {
                                    el.on_click(cx.listener(move |this, _, w, cx| {
                                        cx.stop_propagation();
                                        this.add_p2p_peer(
                                            add_addr.clone(),
                                            add_name.clone(),
                                            w,
                                            cx,
                                        );
                                    }))
                                })
                                .child(if already {
                                    self.ui.text("Added", "已添加")
                                } else {
                                    self.ui.text("Add", "添加")
                                }),
                        ),
                );
            }
        }
        root = root.child(ts_box);

        // 5. Headless daemon tip
        root = root.child(
            div().text_xs().text_color(muted).child(self.ui.text(
                "Tip: Run `writer sync-daemon` on an always-on Mac mini or home server to relay seamlessly between offline devices.",
                "提示：可在常开的 Mac mini 或局域网主机上运行 `writer sync-daemon`，实现跨设备离线上线无缝接力。",
            )),
        );

        root
    }
}
