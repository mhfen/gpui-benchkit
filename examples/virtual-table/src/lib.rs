//! A virtualized table with live-updating rows: the shape of a data-heavy GPUI view.

use std::ops::Range;

use gpui::{
    div, hsla, px, uniform_list, Context, InteractiveElement, IntoElement, ParentElement, Render,
    SharedString, StatefulInteractiveElement, Styled, UniformListScrollHandle, Window,
};

pub const ROW_HEIGHT: f32 = 24.;
pub const HEADER_HEIGHT: f32 = 28.;
pub const SELECTED: gpui::Hsla = gpui::Hsla {
    h: 0.6,
    s: 0.8,
    l: 0.4,
    a: 1.,
};
pub const HOVERED: gpui::Hsla = gpui::Hsla {
    h: 0.6,
    s: 0.3,
    l: 0.25,
    a: 1.,
};

#[derive(Clone)]
pub struct Row {
    pub symbol: SharedString,
    pub price: f64,
    pub volume: u64,
}

pub struct TableView {
    pub rows: Vec<Row>,
    pub scroll: UniformListScrollHandle,
    pub selected: Option<usize>,
    pub hovered: Option<usize>,
    pub clicks: u64,
    /// Row range the list asked for in the last render.
    pub rendered: Range<usize>,
    /// Row updates applied so far.
    pub updates: u64,
    seed: u64,
}

impl TableView {
    pub fn new(row_count: usize) -> Self {
        let rows = (0..row_count)
            .map(|i| Row {
                symbol: format!("SYM{i:06}").into(),
                price: 100. + (i % 97) as f64,
                volume: 1_000 + i as u64,
            })
            .collect();
        Self {
            rows,
            scroll: UniformListScrollHandle::new(),
            selected: None,
            hovered: None,
            clicks: 0,
            rendered: 0..0,
            updates: 0,
            seed: 0x9E37_79B9_7F4A_7C15,
        }
    }

    /// Ticks `count` pseudo-random rows, as a market-data feed would.
    pub fn apply_updates(&mut self, count: usize) {
        for _ in 0..count {
            self.seed = self
                .seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let ix = (self.seed >> 33) as usize % self.rows.len();
            let row = &mut self.rows[ix];
            row.price += ((self.seed >> 20) % 200) as f64 / 100. - 1.;
            row.volume += self.seed % 50;
        }
        self.updates += 1;
    }
}

fn cell(text: impl IntoElement) -> gpui::Div {
    div().w(px(160.)).px_2().child(text)
}

impl Render for TableView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let list = uniform_list(
            "rows",
            self.rows.len(),
            cx.processor(|this, range: Range<usize>, _, cx| {
                this.rendered = range.clone();
                range
                    .map(|ix| {
                        let row = this.rows[ix].clone();
                        let background = if this.selected == Some(ix) {
                            Some(SELECTED)
                        } else if this.hovered == Some(ix) {
                            Some(HOVERED)
                        } else {
                            None
                        };
                        let line = div()
                            .id(ix)
                            .flex()
                            .h(px(ROW_HEIGHT))
                            .items_center()
                            .on_hover(cx.listener(move |v, hovered: &bool, _, cx| {
                                v.hovered = (*hovered).then_some(ix);
                                cx.notify();
                            }))
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.selected = Some(ix);
                                v.clicks += 1;
                                cx.notify();
                            }))
                            .child(cell(row.symbol))
                            .child(cell(format!("{:.2}", row.price)))
                            .child(cell(row.volume.to_string()));
                        match background {
                            Some(color) => line.bg(color),
                            None => line,
                        }
                    })
                    .collect()
            }),
        )
        .track_scroll(&self.scroll)
        .flex_1();

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(hsla(0., 0., 0.1, 1.))
            .text_color(hsla(0., 0., 0.9, 1.))
            .child(
                div()
                    .flex()
                    .h(px(HEADER_HEIGHT))
                    .items_center()
                    .child(cell("Symbol"))
                    .child(cell("Price"))
                    .child(cell("Volume")),
            )
            .child(list)
    }
}
