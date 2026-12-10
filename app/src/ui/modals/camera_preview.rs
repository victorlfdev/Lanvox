use super::*;

/// Shown before the camera goes live, so the person can check framing and pick a device.
pub(super) fn camera_preview(app: &mut LanvoxApp, ctx: &egui::Context) {
    let key = (app.me(), StreamKind::Camera);
    let cams = camera_list(app);
    let mut start = false;
    let response = components::modal(
        ctx,
        "camera-preview",
        "Prévia da câmera",
        components::ModalOptions::new(480.0)
            .primary("Ligar câmera")
            .enabled(!cams.is_empty() && app.client.is_some())
            .secondary("Cancelar"),
        |ui| {
            ui.label(
                RichText::new("Só você vê esta prévia. Os participantes veem a câmera depois que você a ligar.")
                    .small()
                    .color(theme::color(theme::TEXT_MUTED)),
            );
            ui.add_space(8.0);
            let width = ui.available_width();
            let (rect, _) = ui.allocate_exact_size(vec2(width, width * 9.0 / 16.0), Sense::hover());
            ui.painter()
                .rect_filled(rect, 8.0, theme::color(theme::RAIL));
            let picture = app.texture_for(ctx, key);
            // A failed camera is reported as a notice and its preview session is closed.
            let failed = app.camera_preview.is_none();
            if let Some((texture, size)) = picture {
                let scale = (rect.width() / size.x).min(rect.height() / size.y);
                ui.painter().image(
                    texture,
                    Rect::from_center_size(rect.center(), size * scale),
                    Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                    Color32::WHITE,
                );
            } else {
                ui.painter().text(
                    rect.center(),
                    Align2::CENTER_CENTER,
                    if cams.is_empty() {
                        "Nenhuma câmera encontrada."
                    } else if failed {
                        "A câmera não pôde ser aberta. Escolha outra ou tente de novo."
                    } else {
                        "Abrindo a câmera…"
                    },
                    FontId::proportional(14.0),
                    theme::color(theme::TEXT_MUTED),
                );
                ctx.request_repaint_after(Duration::from_millis(100));
            }
            ui.add_space(8.0);
            if !cams.is_empty() {
                let before = (app.settings.camera_index, app.settings.camera.mirror);
                let current = cams
                    .get(app.settings.camera_index as usize)
                    .cloned()
                    .unwrap_or_else(|| cams[0].clone());
                components::form_row(ui, "Câmera", |ui| {
                    egui::ComboBox::from_id_salt("camera-preview-device")
                        .width(ui.available_width().min(320.0))
                        .selected_text(current)
                        .show_ui(ui, |ui| {
                            for (index, name) in cams.iter().enumerate() {
                                ui.selectable_value(
                                    &mut app.settings.camera_index,
                                    index as u32,
                                    name,
                                );
                            }
                        });
                });
                ui.checkbox(&mut app.settings.camera.mirror, "Espelhar minha prévia");
                if (app.settings.camera_index, app.settings.camera.mirror) != before {
                    app.save_preferences();
                    app.restart_camera(ctx);
                }
            }
            let mut ask = app.settings.camera_preview_first;
            if ui
                .checkbox(&mut ask, "Mostrar esta prévia sempre que eu ligar a câmera")
                .changed()
            {
                app.settings.camera_preview_first = ask;
                app.save_preferences();
            }
        },
    );
    if response.primary {
        start = true;
    }
    if start {
        app.modal = Modal::None;
        app.toggle_camera(ctx);
    } else if response.cancelled() {
        app.modal = Modal::None;
        app.camera_preview = None;
        if app.camera.is_none() {
            app.pictures.remove(key);
        }
    }
}

fn camera_list(app: &mut LanvoxApp) -> Vec<String> {
    let missing = app
        .device_cache
        .as_ref()
        .map(|(_, _, cams)| cams.is_empty())
        .unwrap_or(true);
    if missing {
        let cams = crate::media::camera::camera_names();
        match &mut app.device_cache {
            Some((_, _, cached)) => *cached = cams,
            None => app.device_cache = Some((Vec::new(), Vec::new(), cams)),
        }
    }
    app.device_cache
        .as_ref()
        .map(|(_, _, cams)| cams.clone())
        .unwrap_or_default()
}
