//! Property tests of the pure layout function: for any terminal body and any preference, the
//! panes tile the body, the minimums hold or the documented fallback applies, the divider is
//! exactly the border cells that are drawn, and a preference is never altered.
use std::collections::BTreeSet;

use proptest::prelude::*;
use ratatui::layout::Rect;
use turbo_rig_tui::{
    Dock, InspectorLayout, InspectorMode, MIN_CONV_COLS, MIN_CONV_ROWS, MIN_INSP_COLS,
    MIN_INSP_ROWS, arrange,
};

fn preference() -> impl Strategy<Value = InspectorLayout> {
    (
        any::<bool>(),
        prop_oneof![Just(Dock::Right), Just(Dock::Bottom)],
        1u16..1000,
        1u16..1000,
    )
        .prop_map(
            |(visible, dock, right_fraction, bottom_fraction)| InspectorLayout {
                visible,
                dock,
                right_fraction,
                bottom_fraction,
            },
        )
}

fn cells(r: Rect) -> BTreeSet<(u16, u16)> {
    (r.y..r.bottom())
        .flat_map(|y| (r.x..r.right()).map(move |x| (x, y)))
        .collect()
}

proptest! {
    #[test]
    fn panes_tile_the_body_and_follow_the_documented_fallback(
        x in 0u16..20, y in 0u16..20, w in 0u16..260, h in 0u16..100, pref in preference(),
    ) {
        let body = Rect::new(x, y, w, h);
        let before = pref;
        let a = arrange(body, &pref);
        prop_assert_eq!(pref, before, "the preference is not changed");

        let right_fits = w >= MIN_CONV_COLS + MIN_INSP_COLS && h >= MIN_CONV_ROWS;
        let bottom_fits = h >= MIN_CONV_ROWS + MIN_INSP_ROWS && w >= MIN_CONV_COLS;
        let expected = if !pref.visible {
            InspectorMode::Hidden
        } else if pref.dock == Dock::Right && right_fits {
            InspectorMode::Right
        } else if bottom_fits {
            InspectorMode::Bottom
        } else {
            InspectorMode::Tabs
        };
        prop_assert_eq!(a.mode, expected);

        match (a.inspector, a.divider) {
            (None, None) => {
                prop_assert!(matches!(a.mode, InspectorMode::Hidden | InspectorMode::Tabs));
                prop_assert_eq!(a.conversation, body);
            }
            (Some(insp), Some(div)) => {
                let conv = a.conversation;
                // Tile: inside the body, disjoint, and together exactly the body.
                prop_assert!(body.contains(conv.as_position()) || conv.is_empty());
                let (cc, ic) = (cells(conv), cells(insp));
                prop_assert!(cc.is_disjoint(&ic));
                prop_assert_eq!(&cc | &ic, cells(body));
                // Minimums.
                match a.mode {
                    InspectorMode::Right => {
                        prop_assert!(conv.width >= MIN_CONV_COLS && insp.width >= MIN_INSP_COLS);
                        prop_assert!(conv.height >= MIN_CONV_ROWS && insp.height >= MIN_INSP_ROWS);
                    }
                    InspectorMode::Bottom => {
                        prop_assert!(conv.height >= MIN_CONV_ROWS && insp.height >= MIN_INSP_ROWS);
                        prop_assert!(conv.width >= MIN_CONV_COLS && insp.width >= MIN_INSP_COLS);
                    }
                    _ => prop_assert!(false, "a divider only exists in a split"),
                }
                // The divider is exactly the two border lines the panes share.
                let drawn: BTreeSet<(u16, u16)> = if a.mode == InspectorMode::Right {
                    (body.y..body.bottom())
                        .flat_map(|yy| [(conv.right() - 1, yy), (insp.x, yy)])
                        .collect()
                } else {
                    (body.x..body.right())
                        .flat_map(|xx| [(xx, conv.bottom() - 1), (xx, insp.y)])
                        .collect()
                };
                prop_assert_eq!(cells(div), drawn);
            }
            _ => prop_assert!(false, "inspector and divider come together"),
        }
    }

    #[test]
    fn the_stored_fraction_gives_the_conversation_its_share(
        w in 64u16..260, h in 14u16..100, pref in preference(),
    ) {
        let a = arrange(Rect::new(0, 0, w, h), &InspectorLayout { visible: true, ..pref });
        let (total, fraction, min_conv, min_insp, got) = match a.mode {
            InspectorMode::Right => (w, pref.right_fraction, MIN_CONV_COLS, MIN_INSP_COLS, a.conversation.width),
            InspectorMode::Bottom => (h, pref.bottom_fraction, MIN_CONV_ROWS, MIN_INSP_ROWS, a.conversation.height),
            other => return Err(TestCaseError::fail(format!("{other:?} at {w}x{h}"))),
        };
        let want = u16::try_from(u32::from(total) * u32::from(fraction) / 1000).unwrap();
        prop_assert_eq!(got, want.clamp(min_conv, total - min_insp));
    }

    #[test]
    fn a_split_set_in_cells_comes_back_as_those_cells_within_the_minimums(
        w in 64u16..260, h in 14u16..100, cells in -50i32..400, bottom in any::<bool>(),
    ) {
        let dock = if bottom { Dock::Bottom } else { Dock::Right };
        let mut pref = InspectorLayout { dock, ..InspectorLayout::default() };
        let (total, min_conv, min_insp) = if bottom {
            (h, MIN_CONV_ROWS, MIN_INSP_ROWS)
        } else {
            (w, MIN_CONV_COLS, MIN_INSP_COLS)
        };
        pref.set_cells(dock, total, cells);
        let a = arrange(Rect::new(0, 0, w, h), &pref);
        let got = if bottom { a.conversation.height } else { a.conversation.width };
        let want = cells.clamp(i32::from(min_conv), i32::from(total - min_insp));
        prop_assert_eq!(i32::from(got), want);
    }
}
