//! Startup splash screen — a self-contained painter with no app-state coupling.
//!
//! The only piece of application state it needs is the optional logo texture,
//! which the caller passes in. Everything else is drawn procedurally.

use egui::TextureHandle;

/// Paint the startup splash over the whole content area.
///
/// `progress` is in `0.0..=1.0` and drives the bottom progress bar; `logo_texture`
/// is the app logo (a placeholder rectangle is drawn when it is `None`).
pub fn show_splash(ui: &mut egui::Ui, progress: f32, logo_texture: Option<&TextureHandle>) {
    use egui::{Align2, Color32, CornerRadius, FontId, Pos2, Rect, Stroke, Vec2};
    use std::f32::consts::PI;

    let screen = ui.ctx().content_rect();
    let painter = ui.painter();

    // Background
    painter.rect_filled(screen, CornerRadius::ZERO, Color32::from_rgb(10, 14, 26));

    // ── CT gantry ring (bottom-left corner, partially visible) ──────────
    {
        let center = Pos2::new(
            screen.left() - screen.width() * 0.08,
            screen.bottom() + screen.height() * 0.08,
        );
        let r_outer = screen.width() * 0.60;
        let r_inner = r_outer - 28.0;
        let color = Color32::from_rgba_unmultiplied(60, 110, 200, 28);
        let spoke_color = Color32::from_rgba_unmultiplied(60, 110, 200, 18);
        let a_start = -PI * 0.58;
        let a_end = -PI * 0.02;
        let steps = 48usize;
        for i in 0..steps {
            let a0 = a_start + (a_end - a_start) * i as f32 / steps as f32;
            let a1 = a_start + (a_end - a_start) * (i + 1) as f32 / steps as f32;
            let p = |r: f32, a: f32| center + Vec2::new(a.cos() * r, a.sin() * r);
            painter.line_segment([p(r_outer, a0), p(r_outer, a1)], Stroke::new(1.5, color));
            painter.line_segment([p(r_inner, a0), p(r_inner, a1)], Stroke::new(1.0, color));
            if i % 8 == 0 {
                painter.line_segment(
                    [p(r_inner, a0), p(r_outer, a0)],
                    Stroke::new(1.0, spoke_color),
                );
            }
        }
        // Bore opening arc
        let r_bore = r_inner * 0.52;
        let bore_color = Color32::from_rgba_unmultiplied(80, 140, 220, 20);
        for i in 0..steps {
            let a0 = a_start + (a_end - a_start) * i as f32 / steps as f32;
            let a1 = a_start + (a_end - a_start) * (i + 1) as f32 / steps as f32;
            let p = |r: f32, a: f32| center + Vec2::new(a.cos() * r, a.sin() * r);
            painter.line_segment([p(r_bore, a0), p(r_bore, a1)], Stroke::new(1.0, bore_color));
        }
    }

    // ── MPR crosshair markers ────────────────────────────────────────────
    {
        let positions = [
            (
                screen.left() + screen.width() * 0.22,
                screen.top() + screen.height() * 0.28,
            ),
            (
                screen.right() - screen.width() * 0.28,
                screen.top() + screen.height() * 0.22,
            ),
            (
                screen.left() + screen.width() * 0.18,
                screen.bottom() - screen.height() * 0.22,
            ),
        ];
        for (cx, cy) in positions {
            let arm = 44.0;
            let gap = 7.0;
            let c = Color32::from_rgba_unmultiplied(100, 180, 255, 22);
            painter.line_segment(
                [Pos2::new(cx - arm, cy), Pos2::new(cx - gap, cy)],
                Stroke::new(1.0, c),
            );
            painter.line_segment(
                [Pos2::new(cx + gap, cy), Pos2::new(cx + arm, cy)],
                Stroke::new(1.0, c),
            );
            painter.line_segment(
                [Pos2::new(cx, cy - arm), Pos2::new(cx, cy - gap)],
                Stroke::new(1.0, c),
            );
            painter.line_segment(
                [Pos2::new(cx, cy + gap), Pos2::new(cx, cy + arm)],
                Stroke::new(1.0, c),
            );
            painter.circle_stroke(
                Pos2::new(cx, cy),
                18.0,
                Stroke::new(1.0, Color32::from_rgba_unmultiplied(100, 180, 255, 15)),
            );
        }
    }

    // ── MPR view-panel labels ────────────────────────────────────────────
    {
        let lc = Color32::from_rgba_unmultiplied(120, 160, 220, 40);
        let f = FontId::monospace(10.0);
        painter.text(
            Pos2::new(screen.left() + 10.0, screen.top() + 10.0),
            Align2::LEFT_TOP,
            "AXIAL",
            f.clone(),
            lc,
        );
        painter.text(
            Pos2::new(screen.right() - 10.0, screen.top() + 10.0),
            Align2::RIGHT_TOP,
            "CORONAL",
            f.clone(),
            lc,
        );
        painter.text(
            Pos2::new(screen.left() + 10.0, screen.bottom() - 10.0),
            Align2::LEFT_BOTTOM,
            "SAGITTAL",
            f.clone(),
            lc,
        );
        painter.text(
            Pos2::new(screen.right() - 10.0, screen.bottom() - 10.0),
            Align2::RIGHT_BOTTOM,
            "3D",
            f,
            lc,
        );
    }

    // ── Orientation labels (L/R/A/P) around crosshair ───────────────────
    {
        let oc = Color32::from_rgba_unmultiplied(160, 200, 255, 35);
        let f = FontId::monospace(9.0);
        let cx = screen.left() + screen.width() * 0.22;
        let cy = screen.top() + screen.height() * 0.28;
        let d = 58.0;
        painter.text(
            Pos2::new(cx - d, cy),
            Align2::RIGHT_CENTER,
            "R",
            f.clone(),
            oc,
        );
        painter.text(
            Pos2::new(cx + d, cy),
            Align2::LEFT_CENTER,
            "L",
            f.clone(),
            oc,
        );
        painter.text(
            Pos2::new(cx, cy - d),
            Align2::CENTER_BOTTOM,
            "H",
            f.clone(),
            oc,
        );
        painter.text(Pos2::new(cx, cy + d), Align2::CENTER_TOP, "F", f, oc);
    }

    // ── Faint DICOM tag columns ──────────────────────────────────────────
    {
        let tc = Color32::from_rgba_unmultiplied(80, 110, 160, 30);
        let f = FontId::monospace(9.0);
        let row_h = 13.0;

        // Bottom-right: general image/patient tags (inset 48px from right, 55px from bottom)
        let col1: &[&str] = &[
            "(0008,0060) Modality:       CT",
            "(0008,0070) Manufacturer:   ...",
            "(0010,0020) PatientID:       ...",
            "(0020,000D) StudyInstanceUID: ...",
            "(0020,0013) InstanceNumber: 42",
            "(0028,0010) Rows:            512",
            "(0028,0011) Columns:         512",
            "(0028,0030) PixelSpacing:    0.977\\0.977",
            "(0018,0050) SliceThickness:  1.50",
            "(0028,1050) WindowCenter:    40",
            "(0028,1051) WindowWidth:     400",
        ];
        let bx1 = screen.right() - 148.0;
        let by1 = screen.bottom() - 55.0;
        for (i, tag) in col1.iter().enumerate() {
            painter.text(
                Pos2::new(bx1, by1 - i as f32 * row_h),
                Align2::RIGHT_BOTTOM,
                tag,
                f.clone(),
                tc,
            );
        }

        // Bottom-left: RT Plan tags (inset 60px from left, 42px from bottom)
        let col2: &[&str] = &[
            "(300A,0002) RTPlanLabel:       PLAN_01",
            "(300A,000C) RTPlanGeometry:    PATIENT",
            "(300A,00B0) BeamSequence:      [Beam1, Beam2]",
            "(300A,00B2) TreatmentMachineName: LINAC",
            "(300A,00B3) PrimaryDosimeterUnit: MU",
            "(300A,00B8) BeamLimitingDeviceType: ASYMX",
            "(300A,0084) BeamMeterset:      200.0",
            "(300A,0086) BeamDoseType:      PHYSICAL",
            "(300A,0088) FinalCumulativeMetersetWeight: 1.0",
            "(300A,00CA) ControlPointSequence: [CP0..CP359]",
        ];
        let bx2 = screen.left() + 90.0;
        let by2 = screen.bottom() - 42.0;
        for (i, tag) in col2.iter().enumerate() {
            painter.text(
                Pos2::new(bx2, by2 - i as f32 * row_h),
                Align2::LEFT_BOTTOM,
                tag,
                f.clone(),
                tc,
            );
        }

        // Top-right: RT Dose / RT Structure tags (inset 36px from right, 68px from top)
        let col3: &[&str] = &[
            "(3006,0020) StructureSetROISeq: [PTV, GTV, ...]",
            "(3006,0039) ROIContourSequence: [...]",
            "(3006,0084) ReferencedROINumber: 1",
            "(3006,0026) ROIName:             PTV_7000",
            "(3006,002A) ROIDisplayColor:     255\\0\\0",
            "(3004,0002) DoseUnits:           GY",
            "(3004,0004) DoseType:            PHYSICAL",
            "(3004,000A) DoseSummationType:   PLAN",
            "(3004,000E) DoseGridScaling:     1.0e-5",
        ];
        let bx3 = screen.right() - 36.0;
        let ty3 = screen.top() + 68.0;
        for (i, tag) in col3.iter().enumerate() {
            painter.text(
                Pos2::new(bx3, ty3 + i as f32 * row_h),
                Align2::RIGHT_TOP,
                tag,
                f.clone(),
                tc,
            );
        }
    }

    // Center card
    let card_w = 480.0_f32.min(screen.width() - 80.0);
    let card_h = 300.0_f32.min(screen.height() - 80.0);
    let card_rect = Rect::from_center_size(screen.center(), Vec2::new(card_w, card_h));
    painter.rect(
        card_rect,
        CornerRadius::same(12),
        Color32::from_rgba_unmultiplied(22, 30, 52, 230),
        Stroke::new(1.0, Color32::from_rgba_unmultiplied(80, 120, 200, 120)),
        egui::StrokeKind::Outside,
    );

    // Accent top border on card
    let accent = Color32::from_rgb(64, 140, 230);
    painter.line_segment(
        [
            card_rect.left_top() + Vec2::new(12.0, 0.0),
            card_rect.right_top() + Vec2::new(-12.0, 0.0),
        ],
        Stroke::new(2.0, accent),
    );

    // Logo
    let logo_size = Vec2::new(72.0, 72.0);
    let logo_top = card_rect.top() + 30.0;
    let logo_rect = Rect::from_center_size(
        Pos2::new(card_rect.center().x, logo_top + logo_size.y / 2.0),
        logo_size,
    );
    if let Some(tex) = logo_texture {
        painter.image(
            tex.id(),
            logo_rect,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );
    } else {
        painter.rect_filled(
            logo_rect,
            CornerRadius::same(8),
            Color32::from_rgb(40, 80, 160),
        );
    }

    // App title
    let title_y = logo_rect.bottom() + 18.0;
    painter.text(
        Pos2::new(card_rect.center().x, title_y),
        Align2::CENTER_TOP,
        "DICOM Browser",
        FontId::proportional(28.0),
        Color32::WHITE,
    );

    // Subtitle
    painter.text(
        Pos2::new(card_rect.center().x, title_y + 36.0),
        Align2::CENTER_TOP,
        "DICOM Browser and Image Viewer",
        FontId::proportional(14.0),
        Color32::from_rgb(140, 160, 200),
    );

    // Version
    painter.text(
        Pos2::new(card_rect.center().x, title_y + 58.0),
        Align2::CENTER_TOP,
        concat!("v", env!("CARGO_PKG_VERSION")),
        FontId::proportional(12.0),
        Color32::from_rgb(80, 100, 140),
    );

    // Progress bar track
    let bar_margin = 32.0;
    let bar_h = 3.0;
    let bar_y = card_rect.bottom() - 22.0;
    let bar_track = Rect::from_min_max(
        Pos2::new(card_rect.left() + bar_margin, bar_y),
        Pos2::new(card_rect.right() - bar_margin, bar_y + bar_h),
    );
    painter.rect_filled(
        bar_track,
        CornerRadius::same(2),
        Color32::from_rgba_unmultiplied(255, 255, 255, 20),
    );

    // Progress bar fill
    let fill_w = bar_track.width() * progress;
    let bar_fill = Rect::from_min_size(bar_track.min, Vec2::new(fill_w, bar_h));
    painter.rect_filled(bar_fill, CornerRadius::same(2), accent);

    // Disclaimer
    let disclaimer_color = Color32::from_rgba_unmultiplied(180, 60, 60, 200);
    painter.text(
        Pos2::new(screen.center().x, card_rect.bottom() + 16.0),
        Align2::CENTER_TOP,
        "NOT FOR CLINICAL USE \u{2014} This software is not a medical device and must not be used for diagnostic or therapeutic decisions.",
        FontId::proportional(11.0),
        disclaimer_color,
    );
}
