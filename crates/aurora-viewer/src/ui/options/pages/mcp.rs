use super::super::cx::{Cx, field};
use aurora_i18n::tr;

pub fn page(cx: &mut Cx) {
    cx.experimental_notice(tr!("mcp-warning"));
    cx.group(tr!("mcp-server"), |cx| {
        cx.keywords("Model Context Protocol IDMCPServerEnabled")
            .toggle(tr!("mcp-enable"), tr!("mcp-address"), &field!(mcp.enabled));
        if let Some(port) = cx.st.mcp_listening {
            cx.note(&format!("http://127.0.0.1:{port}/mcp"));
        } else if cx.s.mcp.enabled {
            cx.note(tr!("mcp-inactive"));
        }
        cx.row(tr!("mcp-port"), tr!("mcp-address"), &field!(mcp.port), |ui, s| {
            ui.add(
                egui::DragValue::new(&mut s.mcp.port)
                    .range(1024..=u16::MAX)
                    .custom_parser(aurora_i18n::parse_number),
            )
            .changed()
        });
    });
    cx.group(tr!("mcp-access"), |cx| {
        cx.toggle(tr!("mcp-bridge"), "", &field!(mcp.bridge_chat));
        cx.toggle(tr!("mcp-uploads"), "", &field!(mcp.upload_enabled));
        cx.toggle(tr!("mcp-purge"), "", &field!(mcp.purge_enabled));
        cx.toggle(tr!("mcp-money"), "", &field!(mcp.money_enabled));
        cx.subs(!cx.s.mcp.money_enabled, |cx| {
            cx.row(tr!("mcp-cap"), "", &field!(mcp.money_max_amount), |ui, s| {
                ui.add(
                    egui::DragValue::new(&mut s.mcp.money_max_amount)
                        .range(1..=i32::MAX)
                        .custom_parser(aurora_i18n::parse_number),
                )
                .changed()
            });
        });
    });
}
