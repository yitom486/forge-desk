use super::*;
use vt100::{Cell, Color, Screen};

pub(super) const LINE_HEIGHT: f32 = 19.;
fn color(value: Color, default: u32) -> u32 {
    match value {
        Color::Default => default,
        Color::Rgb(r, g, b) => u32::from_be_bytes([0, r, g, b]),
        Color::Idx(n @ 0..=15) => palette().ansi[n as usize],
        Color::Idx(n @ 16..=231) => {
            let i = n - 16;
            let channel = |v| [0, 95, 135, 175, 215, 255][v as usize];
            u32::from_be_bytes([0, channel(i / 36), channel(i / 6 % 6), channel(i % 6)])
        }
        Color::Idx(n) => u32::from(8 + 10 * (n - 232)) * 0x010101,
    }
}

#[derive(PartialEq, Eq, Clone, Copy)]
struct Brush {
    fg: u32,
    bg: u32,
    bold: bool,
    italic: bool,
    underline: bool,
}
impl Brush {
    fn cell(cell: &Cell, selected: bool) -> Self {
        let mut fg = color(cell.fgcolor(), palette().text);
        let mut bg = color(cell.bgcolor(), palette().background);
        if cell.inverse() {
            std::mem::swap(&mut fg, &mut bg);
        }
        if cell.dim() {
            fg = ((fg & 0xfefefe) >> 1) + ((bg & 0xfefefe) >> 1);
        }
        if selected {
            fg = palette().background;
            bg = palette().accent;
        }
        Self {
            fg,
            bg,
            bold: cell.bold(),
            italic: cell.italic(),
            underline: cell.underline(),
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Grid {
    pub bounds: Bounds<Pixels>,
    pub cell: Pixels,
    font_size: Pixels,
}

fn mono() -> Font {
    font(if cfg!(windows) {
        "Consolas"
    } else if cfg!(target_os = "macos") {
        "Menlo"
    } else {
        "DejaVu Sans Mono"
    })
}
impl Grid {
    pub fn measure(bounds: Bounds<Pixels>, w: &Window) -> Self {
        let font_size = px(if bounds.size.width < px(480.) {
            12.
        } else {
            14.
        });
        let id = w.text_system().resolve_font(&mono());
        let cell = w
            .text_system()
            .em_advance(id, font_size)
            .unwrap_or(font_size * 0.6)
            .max(px(1.));
        Self {
            bounds,
            cell,
            font_size,
        }
    }
    pub fn size(self) -> PtySize {
        PtySize {
            cols: ((self.bounds.size.width / self.cell) as u16).clamp(2, 1024),
            rows: ((self.bounds.size.height / px(LINE_HEIGHT)) as u16).clamp(1, 512),
            ..Default::default()
        }
    }
    pub fn origin(self, row: u16, col: u16) -> Point<Pixels> {
        self.bounds.origin + point(self.cell * f32::from(col), px(LINE_HEIGHT * f32::from(row)))
    }
    pub fn hit(self, p: Point<Pixels>, screen: &Screen) -> Position {
        let offset = p - self.bounds.origin;
        let (rows, cols) = screen.size();
        let row = ((offset.y / px(LINE_HEIGHT)) as u16).min(rows.get() - 1);
        let x = offset.x / self.cell;
        let index = (x as u16).min(cols.get() - 1);
        // Hit-test the closest insertion boundary, never the middle of a wide glyph.
        let col = match screen.cell(row, index) {
            Some(c) if c.is_wide_continuation() => index + 1,
            Some(c) if c.is_wide() => index,
            _ => (x.round() as u16).min(cols.get()),
        };
        Position(row as i32 - screen.scrollback() as i32, col)
    }

    fn paint_run(
        self,
        origin: Point<Pixels>,
        width: Pixels,
        brush: Brush,
        text: String,
        w: &mut Window,
        cx: &mut App,
    ) {
        if brush.bg != palette().background {
            w.paint_quad(fill(
                Bounds::new(origin, size(width, px(LINE_HEIGHT))),
                rgb(brush.bg),
            ));
        }
        if !brush.underline && text.trim().is_empty() {
            return;
        }
        let mut font = mono();
        if brush.bold {
            font.weight = FontWeight::BOLD;
        }
        if brush.italic {
            font.style = FontStyle::Italic;
        }
        let run = TextRun {
            len: text.len(),
            font,
            color: rgb(brush.fg).into(),
            background_color: None,
            underline: brush.underline.then(|| UnderlineStyle {
                thickness: px(1.),
                ..Default::default()
            }),
            strikethrough: None,
        };
        let line = w
            .text_system()
            .shape_line(text.into(), self.font_size, &[run], Some(self.cell));
        let _ = line.paint(origin, px(LINE_HEIGHT), TextAlign::Left, None, w, cx);
    }
}
impl Terminal {
    pub(super) fn layout_grid(
        &mut self,
        bounds: Bounds<Pixels>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.grid = Grid::measure(bounds, w);
        let next = self.grid.size();
        let (rows, cols) = self.parser.screen().size();
        if (rows.get(), cols.get()) == (next.rows, next.cols) {
            return;
        }
        if self.shell.as_ref().is_some_and(|shell| !shell.resize(next)) {
            self.notice = "终端忙，稍后重试调整尺寸".into();
            return;
        }
        self.parser
            .set_size(next.rows.try_into().unwrap(), next.cols.try_into().unwrap());
        self.selection = Selection::Idle;
        let owner = cx.weak_entity();
        w.on_next_frame(move |_, cx| {
            let _ = owner.update(cx, |_, cx| cx.notify());
        });
    }

    pub(super) fn paint_grid(&self, w: &mut Window, cx: &mut Context<Self>) {
        let grid = self.grid;
        let screen = self.parser.screen();
        let (rows, cols) = screen.size();
        let selection = self.selection.range();
        for row in 0..rows.get() {
            let mut col = 0;
            let y = row as i32 - screen.scrollback() as i32;
            let style = |cell: &Cell, x| {
                Brush::cell(
                    cell,
                    selection
                        .as_ref()
                        .is_some_and(|r| r.contains(&Position(y, x))),
                )
            };
            while col < cols.get() {
                let Some(cell) = screen.cell(row, col) else {
                    break;
                };
                if cell.is_wide_continuation() {
                    col += 1;
                    continue;
                }
                let brush = style(cell, col);
                let start = col;
                let mut text = String::new();
                // Shape adjacent ASCII together. Give each wide or composed cell
                // its own origin so a fallback font cannot shift subsequent columns.
                while let Some(c) = screen.cell(row, col) {
                    if col >= cols.get()
                        || (col > start && (!c.contents().is_ascii() || style(c, col) != brush))
                    {
                        break;
                    }
                    if c.has_contents() {
                        text.push_str(c.contents());
                    } else {
                        text.push(' ');
                    }
                    col += if c.is_wide() { 2 } else { 1 };
                    if !c.contents().is_ascii() {
                        break;
                    }
                }
                grid.paint_run(
                    grid.origin(row, start),
                    grid.cell * f32::from(col - start),
                    brush,
                    text,
                    w,
                    cx,
                );
            }
        }
        if !self.running() {
            return;
        }
        w.handle_input(
            &self.focus,
            ElementInputHandler::new(grid.bounds, cx.entity()),
            cx,
        );
        if screen.scrollback() != 0 {
            return;
        }
        let (row, col) = screen.cursor_position();
        let col = col.min(cols.get() - 1);
        let origin = grid.origin(row, col);
        if !self.ime.text.is_empty() && self.focus.is_focused(w) {
            let width = grid.cell * self.ime.text.encode_utf16().count() as f32;
            let pos = point(
                origin
                    .x
                    .min(grid.bounds.right() - width)
                    .max(grid.bounds.left()),
                origin.y,
            );
            grid.paint_run(
                pos,
                width,
                Brush {
                    fg: palette().text,
                    bg: palette().surface,
                    bold: false,
                    italic: false,
                    underline: true,
                },
                self.ime.text.clone(),
                w,
                cx,
            );
        } else if !screen.hide_cursor() {
            let width = if screen.cell(row, col).is_some_and(Cell::is_wide) {
                grid.cell * 2.
            } else {
                grid.cell
            };
            w.paint_quad(fill(
                Bounds::new(
                    origin + point(px(0.), px(LINE_HEIGHT - 2.)),
                    size(width, px(2.)),
                ),
                rgb(palette().accent),
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Brush, Color, color, palette};
    #[test]
    fn indexed_rgb_and_inverse_are_preserved() {
        assert_eq!(color(Color::Idx(16), palette().text), 0);
        assert_eq!(color(Color::Idx(231), palette().background), 0xffffff);
        assert_eq!(color(Color::Idx(232), palette().background), 0x080808);
        assert_eq!(color(Color::Idx(255), palette().background), 0xeeeeee);
        let mut parser = vt100::Parser::default();
        parser.process(b"\x1b[1;4;91;48;5;196mA\x1b[7;38;2;1;2;3mB");
        let a = Brush::cell(parser.screen().cell(0, 0).unwrap(), false);
        assert_eq!((a.fg, a.bg), (palette().ansi[9], 0xff0000));
        assert!(a.bold && a.underline);
        let b = Brush::cell(parser.screen().cell(0, 1).unwrap(), false);
        assert_eq!((b.fg, b.bg), (0xff0000, 0x010203));
    }
}
