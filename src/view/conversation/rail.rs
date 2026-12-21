use super::*;

fn markers(count: usize, active: usize, capacity: usize) -> Vec<usize> {
    let slots = count.min(capacity.max(3));
    if count <= slots {
        return (0..count).collect();
    }
    let last = count - 1;
    let mut ticks = (0..slots)
        .map(|i| (i * last).div_ceil(slots - 1))
        .collect::<Vec<_>>();
    if ticks.binary_search(&active).is_err() {
        let nearest = ((active * (slots - 1) + last / 2) / last).clamp(1, slots - 2);
        ticks[nearest] = active;
    }
    ticks
}

impl Desk {
    pub(super) fn turn_rail(&self, count: usize, cx: &Context<Self>) -> impl IntoElement {
        let last = count - 1;
        let active = if self.follows_reply() {
            last
        } else {
            let top = self.transcript_list.logical_scroll_top().item_ix;
            self.reading.rows.turn_at(top).min(last)
        };
        let height = f32::from(self.transcript_list.viewport_bounds().size.height);
        let capacity = ((height / 23.) as usize).clamp(3, 24);
        v_flex()
            .w(px(20.))
            .h_full()
            .flex_shrink_0()
            .justify_around()
            .overflow_hidden()
            .children(markers(count, active, capacity).into_iter().map(|ix| {
                let text = self
                    .data
                    .turns
                    .get(ix)
                    .map(|t| t.input.as_str())
                    .unwrap_or(&self.question);
                let preview = text
                    .trim_start()
                    .chars()
                    .take(56)
                    .collect::<String>()
                    .replace(['\n', '\r'], " ");
                let label = format!("第 {} 轮 · {}", ix + 1, preview);
                let current = active == ix;
                Button::new(("turn-marker", ix))
                    .ghost()
                    .small()
                    .p_0()
                    .w(px(20.))
                    .h(px(22.))
                    .tooltip(label.clone())
                    .accessibility_label(label)
                    .child(
                        div()
                            .w(px(if current { 10. } else { 6. }))
                            .h(px(if current { 3. } else { 2. }))
                            .rounded_full()
                            .bg(rgb(if current {
                                palette().text
                            } else {
                                palette().muted
                            }))
                            .opacity(if current { 1. } else { 0.54 }),
                    )
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.show_row(s.reading.rows.first(ix));
                        s.notify_timeline(cx);
                    }))
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::markers;
    #[test]
    fn sparse_ticks_keep_both_ends_and_current_turn() {
        for count in 3..130 {
            for ix in 0..count {
                let ticks = markers(count, ix, 13);
                assert_eq!(ticks[0], 0);
                assert_eq!(ticks.last(), Some(&(count - 1)));
                assert!(ticks.contains(&ix));
                assert!(ticks.len() <= 13 && ticks.windows(2).all(|w| w[0] < w[1]));
            }
        }
    }
}
