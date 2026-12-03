//! 分屏同步滚动映射与分隔条比例约束（纯计算与状态定义）。

use std::ops::Range;

/// 默认分屏比例（左右各占 50%）。
pub const DEFAULT_SPLIT_RATIO: f32 = 0.5;
/// 分屏每一侧的最小绝对宽度（逻辑像素）。
pub const SPLIT_MIN_PANE_PX: f32 = 200.0;
/// 分屏每一侧的最小相对宽度比例。
pub const SPLIT_MIN_PANE_FRAC: f32 = 0.20;
/// 分屏分隔线左右各自的交互热区半宽（总热区宽度为 8px）。
pub const SPLIT_DIVIDER_HIT_HALF_PX: f32 = 4.0;

/// 编辑区 TextEdit 顶部内边距（与 `editor::show` 中的 Margin::top 保持一致）。
pub const EDITOR_TOP_MARGIN: f32 = 14.0;
/// 预览区 Frame 顶部内边距（与 `PreviewState::ui` 中的 Margin::top 保持一致）。
pub const PREVIEW_TOP_MARGIN: f32 = 12.0;

const TAIL_BLEND_START: f32 = 0.85;

/// 约束分屏比例 `ratio`，确保每一侧最小宽度不小于 `max(200.0, avail_width * 0.20)`。
/// 当可用宽度不足 `400.0` 或输入包含非有限值时安全回退到 `0.5`。
pub fn clamp_split_ratio(ratio: f32, avail_width: f32) -> f32 {
    if !avail_width.is_finite() || avail_width < SPLIT_MIN_PANE_PX * 2.0 {
        return DEFAULT_SPLIT_RATIO;
    }
    let r = if ratio.is_finite() { ratio } else { DEFAULT_SPLIT_RATIO };
    let min_pane = SPLIT_MIN_PANE_PX.max(avail_width * SPLIT_MIN_PANE_FRAC);
    let min_ratio = (min_pane / avail_width).clamp(0.0, 0.5);
    let max_ratio = (1.0 - min_ratio).max(min_ratio);
    r.clamp(min_ratio, max_ratio)
}

/// 根据可用区域左侧 X 坐标、可用宽度和分屏比例计算取整后的分隔线 X 坐标。
pub fn split_divider_x(avail_left: f32, avail_width: f32, ratio: f32) -> f32 {
    let clamped = clamp_split_ratio(ratio, avail_width);
    let left = if avail_left.is_finite() { avail_left } else { 0.0 };
    let width = if avail_width.is_finite() {
        avail_width.max(0.0)
    } else {
        0.0
    };
    (left + width * clamped).round()
}

/// 根据指针 X 坐标计算并约束新的分屏比例。
pub fn split_ratio_from_pointer(pointer_x: f32, avail_left: f32, avail_width: f32) -> f32 {
    if !pointer_x.is_finite() || !avail_left.is_finite() || !avail_width.is_finite() || avail_width <= 0.0 {
        return DEFAULT_SPLIT_RATIO;
    }
    clamp_split_ratio((pointer_x - avail_left) / avail_width, avail_width)
}

/// 预览块坐标：块索引 + 块内比例 `[0.0, 1.0]`。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BlockPos {
    pub index: usize,
    pub fraction: f32,
}

/// 分屏滚动当前主导方，用于防止左右互相反馈循环。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ScrollLeader {
    #[default]
    None,
    Editor,
    Preview,
}

/// 由预览区滚动产生的待应用编辑区滚动目标。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PendingEditorScroll {
    pub target_byte: usize,
    pub preview_scroll_y: f32,
    pub preview_max_scroll_y: f32,
}

/// 单文档的分屏同步滚动状态机。
#[derive(Clone, Debug)]
pub struct ScrollSyncState {
    pub leader: ScrollLeader,
    pub has_editor_frame: bool,
    pub last_editor_scroll_y: f32,
    pub last_editor_max_scroll_y: f32,
    pub last_editor_cursor_char: Option<usize>,
    pub last_editor_version: u64,
    pub ignore_version_for_editor: Option<u64>,
    pub editor_dirty_sync: bool,
    pub pending_editor_scroll: Option<PendingEditorScroll>,

    pub has_preview_frame: bool,
    pub last_preview_scroll_y: f32,
    pub last_preview_max_scroll_y: f32,
    pub pending_preview_scroll_y: Option<f32>,
    pub last_synced_version: u64,
}

impl Default for ScrollSyncState {
    fn default() -> Self {
        Self {
            leader: ScrollLeader::None,
            has_editor_frame: false,
            last_editor_scroll_y: 0.0,
            last_editor_max_scroll_y: 0.0,
            last_editor_cursor_char: None,
            last_editor_version: 1,
            ignore_version_for_editor: None,
            editor_dirty_sync: false,
            pending_editor_scroll: None,
            has_preview_frame: false,
            last_preview_scroll_y: 0.0,
            last_preview_max_scroll_y: 0.0,
            pending_preview_scroll_y: None,
            last_synced_version: 0,
        }
    }
}

impl ScrollSyncState {
    /// 清除待应用的跨面板同步指令。
    pub fn clear_pending(&mut self) {
        self.pending_editor_scroll = None;
        self.pending_preview_scroll_y = None;
        self.editor_dirty_sync = false;
    }

    /// 重置滚动主导方与待同步状态（用于显式双向跳转后避免互抢）。
    pub fn reset(&mut self) {
        self.leader = ScrollLeader::None;
        self.clear_pending();
    }
}

fn smoothstep(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// 将源码字节偏移映射到对应的预览顶层块索引与块内比例 `[0.0, 1.0]`。
pub fn byte_to_block_pos(byte_offset: usize, block_ranges: &[Range<usize>]) -> Option<BlockPos> {
    if block_ranges.is_empty() {
        return None;
    }
    if byte_offset <= block_ranges[0].start {
        return Some(BlockPos {
            index: 0,
            fraction: 0.0,
        });
    }
    let next_idx = block_ranges.partition_point(|r| r.start <= byte_offset);
    let idx = next_idx.saturating_sub(1).min(block_ranges.len() - 1);
    let r = &block_ranges[idx];
    if byte_offset >= r.end {
        return Some(BlockPos {
            index: idx,
            fraction: 1.0,
        });
    }
    let span = r.end.saturating_sub(r.start);
    let fraction = if span == 0 {
        0.0
    } else {
        ((byte_offset - r.start) as f32 / span as f32).clamp(0.0, 1.0)
    };
    Some(BlockPos { index: idx, fraction })
}

/// 将预览块索引与块内比例反向映射回源码字节偏移。
pub fn block_pos_to_byte(pos: BlockPos, block_ranges: &[Range<usize>]) -> usize {
    if block_ranges.is_empty() {
        return 0;
    }
    let idx = pos.index.min(block_ranges.len() - 1);
    let frac = if pos.fraction.is_finite() {
        pos.fraction.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let r = &block_ranges[idx];
    let span = r.end.saturating_sub(r.start);
    let delta = ((span as f64) * (frac as f64)).round() as usize;
    r.start.saturating_add(delta).min(r.end)
}

/// 构建长度为 `block_heights.len() + 1` 的预览块累计高度前缀和数组。
///
/// 第 0 块区间为 `[0.0, top_margin + h0]`，第 `i`（`i >= 1`）块区间为 `[cum[i], cum[i] + hi]`，
/// 确保第 0 块顶部与滚动起点 `0.0` 连续对齐。
#[cfg(test)]
pub fn build_cumulative_heights(block_heights: &[f32], top_margin: f32) -> Vec<f32> {
    let mut cum = Vec::with_capacity(block_heights.len() + 1);
    cum.push(0.0);
    let mut acc = 0.0_f32;
    let margin = if top_margin.is_finite() {
        top_margin.max(0.0)
    } else {
        0.0
    };
    for (i, &h) in block_heights.iter().enumerate() {
        let valid_h = if h.is_finite() { h.max(0.0) } else { 0.0 };
        if i == 0 {
            acc += margin;
        }
        acc += valid_h;
        cum.push(acc);
    }
    cum
}

/// 复用缓冲区填充预览块累计高度数组，缺省块高使用 `fallback_height`。
pub fn fill_cumulative_heights(heights: &[Option<f32>], fallback_height: f32, top_margin: f32, out: &mut Vec<f32>) {
    out.clear();
    out.reserve(heights.len() + 1);
    out.push(0.0);
    let mut acc = 0.0_f32;
    let margin = if top_margin.is_finite() {
        top_margin.max(0.0)
    } else {
        0.0
    };
    let fb = if fallback_height.is_finite() {
        fallback_height.max(0.0)
    } else {
        0.0
    };
    for (i, h_opt) in heights.iter().enumerate() {
        let h = match h_opt {
            Some(v) if v.is_finite() => v.max(0.0),
            Some(_) => 0.0,
            None => fb,
        };
        if i == 0 {
            acc += margin;
        }
        acc += h;
        out.push(acc);
    }
}

/// 根据 `BlockPos` 与累计高度数组计算预览内容中的 Y 坐标。
pub fn preview_y_from_block_pos(pos: BlockPos, cum_heights: &[f32]) -> f32 {
    if cum_heights.len() < 2 {
        return 0.0;
    }
    let n = cum_heights.len() - 1;
    let idx = pos.index.min(n - 1);
    let frac = if pos.fraction.is_finite() {
        pos.fraction.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let start = cum_heights[idx];
    let end = cum_heights[idx + 1];
    start + (end - start).max(0.0) * frac
}

/// 根据预览滚动 Y 坐标与累计高度数组反查所在的 `BlockPos`。
pub fn block_pos_from_preview_y(preview_y: f32, cum_heights: &[f32]) -> Option<BlockPos> {
    if cum_heights.len() < 2 {
        return None;
    }
    if !preview_y.is_finite() || preview_y <= cum_heights[0] {
        return Some(BlockPos {
            index: 0,
            fraction: 0.0,
        });
    }
    let n = cum_heights.len() - 1;
    let total = cum_heights[n];
    if preview_y >= total {
        return Some(BlockPos {
            index: n - 1,
            fraction: 1.0,
        });
    }
    let next_idx = cum_heights[1..=n].partition_point(|&h| h <= preview_y);
    let idx = next_idx.min(n - 1);
    let start = cum_heights[idx];
    let end = cum_heights[idx + 1];
    let span = (end - start).max(0.0);
    let fraction = if span <= 0.0 {
        0.0
    } else {
        ((preview_y - start) / span).clamp(0.0, 1.0)
    };
    Some(BlockPos { index: idx, fraction })
}

/// 编辑区 -> 预览区：根据编辑区顶部字节位置、编辑区滚动进度与预览块累计高度计算预览区目标 Y 偏移。
///
/// 保证文档开头（`0.0`）与结尾（`preview_max_scroll_y`）精确对齐。
pub fn editor_to_preview_scroll(
    editor_top_byte: usize,
    editor_scroll_y: f32,
    editor_max_scroll_y: f32,
    block_ranges: &[Range<usize>],
    cum_heights: &[f32],
    preview_max_scroll_y: f32,
) -> f32 {
    if !editor_max_scroll_y.is_finite()
        || !preview_max_scroll_y.is_finite()
        || editor_max_scroll_y <= 0.0
        || preview_max_scroll_y <= 0.0
    {
        return 0.0;
    }
    if !editor_scroll_y.is_finite() || editor_scroll_y <= 0.0 {
        return 0.0;
    }
    if editor_scroll_y >= editor_max_scroll_y {
        return preview_max_scroll_y;
    }

    let ed_ratio = (editor_scroll_y / editor_max_scroll_y).clamp(0.0, 1.0);
    let block_count = block_ranges.len().min(cum_heights.len().saturating_sub(1));
    let base_y = if block_count == 0 {
        ed_ratio * preview_max_scroll_y
    } else {
        let pos = byte_to_block_pos(editor_top_byte, &block_ranges[..block_count]).unwrap_or(BlockPos {
            index: 0,
            fraction: 0.0,
        });
        preview_y_from_block_pos(pos, &cum_heights[..=block_count]).clamp(0.0, preview_max_scroll_y)
    };

    if ed_ratio > TAIL_BLEND_START {
        let w = smoothstep((ed_ratio - TAIL_BLEND_START) / (1.0 - TAIL_BLEND_START));
        (base_y + (preview_max_scroll_y - base_y) * w).clamp(0.0, preview_max_scroll_y)
    } else {
        base_y.clamp(0.0, preview_max_scroll_y)
    }
}

/// 预览区 -> 编辑区：根据预览区当前滚动 Y 偏移映射回对应的源码字节位置。
pub fn preview_scroll_to_byte(
    preview_scroll_y: f32,
    preview_max_scroll_y: f32,
    block_ranges: &[Range<usize>],
    cum_heights: &[f32],
    text_len: usize,
) -> usize {
    if text_len == 0
        || !preview_max_scroll_y.is_finite()
        || preview_max_scroll_y <= 0.0
        || !preview_scroll_y.is_finite()
        || preview_scroll_y <= 0.0
    {
        return 0;
    }
    if preview_scroll_y >= preview_max_scroll_y {
        return text_len;
    }

    let block_count = block_ranges.len().min(cum_heights.len().saturating_sub(1));
    if block_count == 0 {
        let ratio = (preview_scroll_y / preview_max_scroll_y).clamp(0.0, 1.0);
        return ((text_len as f64) * (ratio as f64)).round() as usize;
    }
    let pos = block_pos_from_preview_y(preview_scroll_y, &cum_heights[..=block_count]).unwrap_or(BlockPos {
        index: 0,
        fraction: 0.0,
    });
    block_pos_to_byte(pos, &block_ranges[..block_count]).min(text_len)
}

/// 预览区 -> 编辑区：结合目标字节在编辑区 galley 中的 Y 坐标与尾部平滑收敛，计算编辑区最终滚动 Y 偏移。
pub fn resolve_editor_scroll_y(
    preview_scroll_y: f32,
    preview_max_scroll_y: f32,
    block_y_in_editor: f32,
    editor_max_scroll_y: f32,
) -> f32 {
    if !editor_max_scroll_y.is_finite()
        || !preview_max_scroll_y.is_finite()
        || editor_max_scroll_y <= 0.0
        || preview_max_scroll_y <= 0.0
    {
        return 0.0;
    }
    if !preview_scroll_y.is_finite() || preview_scroll_y <= 0.0 {
        return 0.0;
    }
    if preview_scroll_y >= preview_max_scroll_y {
        return editor_max_scroll_y;
    }

    let prev_ratio = (preview_scroll_y / preview_max_scroll_y).clamp(0.0, 1.0);
    let base_y = if block_y_in_editor.is_finite() {
        block_y_in_editor.clamp(0.0, editor_max_scroll_y)
    } else {
        prev_ratio * editor_max_scroll_y
    };

    if prev_ratio > TAIL_BLEND_START {
        let w = smoothstep((prev_ratio - TAIL_BLEND_START) / (1.0 - TAIL_BLEND_START));
        (base_y + (editor_max_scroll_y - base_y) * w).clamp(0.0, editor_max_scroll_y)
    } else {
        base_y.clamp(0.0, editor_max_scroll_y)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_ratio_clamping_respects_min_width_and_narrow_fallback() {
        // 宽屏 1600px：每侧最小 max(200, 320) = 320px -> [0.20, 0.80]
        assert!((clamp_split_ratio(0.5, 1600.0) - 0.5).abs() < 1e-6);
        assert!((clamp_split_ratio(0.05, 1600.0) - 0.2).abs() < 1e-6);
        assert!((clamp_split_ratio(0.95, 1600.0) - 0.8).abs() < 1e-6);

        // 中屏 800px：每侧最小 max(200, 160) = 200px -> [0.25, 0.75]
        assert!((clamp_split_ratio(0.1, 800.0) - 0.25).abs() < 1e-6);
        assert!((clamp_split_ratio(0.9, 800.0) - 0.75).abs() < 1e-6);

        // 边界 400px：两侧各 200px -> 仅允许 0.5
        assert!((clamp_split_ratio(0.1, 400.0) - 0.5).abs() < 1e-6);
        assert!((clamp_split_ratio(0.9, 400.0) - 0.5).abs() < 1e-6);

        // 窄窗口 < 400px：安全回退 0.5，不 panic 也无负宽
        assert!((clamp_split_ratio(0.2, 350.0) - 0.5).abs() < 1e-6);
        assert!((clamp_split_ratio(0.8, 120.0) - 0.5).abs() < 1e-6);
        assert!((clamp_split_ratio(0.8, 0.0) - 0.5).abs() < 1e-6);
        assert!((clamp_split_ratio(0.8, -50.0) - 0.5).abs() < 1e-6);

        // 非有限值安全回退
        assert!((clamp_split_ratio(f32::NAN, 1000.0) - 0.5).abs() < 1e-6);
        assert!((clamp_split_ratio(f32::INFINITY, 1000.0) - 0.5).abs() < 1e-6);
        assert!((clamp_split_ratio(f32::NEG_INFINITY, 1000.0) - 0.5).abs() < 1e-6);
        assert!((clamp_split_ratio(0.3, f32::NAN) - 0.5).abs() < 1e-6);
        assert!((clamp_split_ratio(0.3, f32::INFINITY) - 0.5).abs() < 1e-6);

        // 指针转换与 mid_x
        assert!((split_divider_x(100.0, 1000.0, 0.5) - 600.0).abs() < 1e-6);
        assert!((split_ratio_from_pointer(150.0, 100.0, 1000.0) - 0.2).abs() < 1e-6);
        assert!((split_ratio_from_pointer(1050.0, 100.0, 1000.0) - 0.8).abs() < 1e-6);
        assert!((split_ratio_from_pointer(f32::NAN, 100.0, 1000.0) - 0.5).abs() < 1e-6);
    }

    #[test]
    fn byte_and_block_pos_roundtrip_handles_boundaries_gaps_and_outliers() {
        let ranges = vec![10..30, 35..75, 80..120];

        // 空块列表
        assert_eq!(byte_to_block_pos(15, &[]), None);
        assert_eq!(
            block_pos_to_byte(
                BlockPos {
                    index: 0,
                    fraction: 0.5
                },
                &[]
            ),
            0
        );

        // 首块之前与起点
        assert_eq!(
            byte_to_block_pos(0, &ranges),
            Some(BlockPos {
                index: 0,
                fraction: 0.0
            })
        );
        assert_eq!(
            byte_to_block_pos(10, &ranges),
            Some(BlockPos {
                index: 0,
                fraction: 0.0
            })
        );

        // 块内插值
        let mid = byte_to_block_pos(20, &ranges).unwrap();
        assert_eq!(mid.index, 0);
        assert!((mid.fraction - 0.5).abs() < 1e-6);
        assert_eq!(block_pos_to_byte(mid, &ranges), 20);

        // 块间空隙（30..35）归于上一块结尾
        assert_eq!(
            byte_to_block_pos(32, &ranges),
            Some(BlockPos {
                index: 0,
                fraction: 1.0
            })
        );
        assert_eq!(
            byte_to_block_pos(35, &ranges),
            Some(BlockPos {
                index: 1,
                fraction: 0.0
            })
        );

        // 超界字节偏移钳位到末尾块末尾
        assert_eq!(
            byte_to_block_pos(999, &ranges),
            Some(BlockPos {
                index: 2,
                fraction: 1.0
            })
        );
        assert_eq!(
            block_pos_to_byte(
                BlockPos {
                    index: 99,
                    fraction: 1.5
                },
                &ranges
            ),
            120
        );
        assert_eq!(
            block_pos_to_byte(
                BlockPos {
                    index: 1,
                    fraction: f32::NAN
                },
                &ranges
            ),
            35
        );
    }

    #[test]
    fn preview_y_and_block_pos_mapping_single_and_multi_block() {
        // 空高度数组
        let empty_cum = build_cumulative_heights(&[], 12.0);
        assert_eq!(empty_cum, vec![0.0]);
        assert_eq!(block_pos_from_preview_y(50.0, &empty_cum), None);
        assert!(
            (preview_y_from_block_pos(
                BlockPos {
                    index: 0,
                    fraction: 0.5
                },
                &empty_cum
            ) - 0.0)
                .abs()
                < 1e-6
        );

        // 单块文档
        let single_cum = build_cumulative_heights(&[188.0], 12.0);
        assert_eq!(single_cum, vec![0.0, 200.0]);
        let p_mid = block_pos_from_preview_y(100.0, &single_cum).unwrap();
        assert_eq!(p_mid.index, 0);
        assert!((p_mid.fraction - 0.5).abs() < 1e-6);
        assert!((preview_y_from_block_pos(p_mid, &single_cum) - 100.0).abs() < 1e-6);

        // 多块文档（含 0 高度块）
        let multi_cum = build_cumulative_heights(&[88.0, 0.0, 150.0], 12.0);
        assert_eq!(multi_cum, vec![0.0, 100.0, 100.0, 250.0]);
        assert_eq!(
            block_pos_from_preview_y(-10.0, &multi_cum),
            Some(BlockPos {
                index: 0,
                fraction: 0.0
            })
        );
        let p2 = block_pos_from_preview_y(175.0, &multi_cum).unwrap();
        assert_eq!(p2.index, 2);
        assert!((p2.fraction - 0.5).abs() < 1e-6);
        assert_eq!(
            block_pos_from_preview_y(500.0, &multi_cum),
            Some(BlockPos {
                index: 2,
                fraction: 1.0
            })
        );
    }

    #[test]
    fn end_to_end_forward_and_reverse_scroll_align_endpoints_and_monotonicity() {
        let ranges = vec![0..100, 102..302, 304..604, 606..1000];
        let cum = build_cumulative_heights(&[100.0, 400.0, 600.0, 900.0], 12.0);
        let ed_max = 1200.0;
        let prev_max = 1500.0;

        // 起点精确对齐 0.0
        assert!((editor_to_preview_scroll(0, 0.0, ed_max, &ranges, &cum, prev_max) - 0.0).abs() < 1e-6);
        assert_eq!(preview_scroll_to_byte(0.0, prev_max, &ranges, &cum, 1000), 0);
        assert!((resolve_editor_scroll_y(0.0, prev_max, 0.0, ed_max) - 0.0).abs() < 1e-6);

        // 终点精确对齐最大可滚动距离
        assert!((editor_to_preview_scroll(750, ed_max, ed_max, &ranges, &cum, prev_max) - prev_max).abs() < 1e-4);
        assert_eq!(preview_scroll_to_byte(prev_max, prev_max, &ranges, &cum, 1000), 1000);
        assert!((resolve_editor_scroll_y(prev_max, prev_max, 900.0, ed_max) - ed_max).abs() < 1e-4);

        // 块内插值正向映射（第 2 块中间 byte=202 -> frac=0.5 -> 112 + 0.5*400 = 312）
        let py = editor_to_preview_scroll(202, 300.0, ed_max, &ranges, &cum, prev_max);
        assert!((py - 312.0).abs() < 1e-4);
        assert_eq!(preview_scroll_to_byte(py, prev_max, &ranges, &cum, 1000), 202);

        // 空文档与不可滚动文档边界
        assert!((editor_to_preview_scroll(0, 0.0, 0.0, &[], &[0.0], 500.0) - 0.0).abs() < 1e-6);
        assert!((editor_to_preview_scroll(0, 100.0, 200.0, &[], &[0.0], 0.0) - 0.0).abs() < 1e-6);
        assert!((editor_to_preview_scroll(0, 100.0, 200.0, &[], &[0.0], 600.0) - 300.0).abs() < 1e-4);
        assert_eq!(preview_scroll_to_byte(300.0, 600.0, &[], &[0.0], 100), 50);

        // 全程单调非递减
        let mut prev_y = -1.0_f32;
        for step in 0..=100 {
            let t = step as f32 / 100.0;
            let ed_y = ed_max * t;
            let top_byte = (800.0 * t) as usize;
            let out_y = editor_to_preview_scroll(top_byte, ed_y, ed_max, &ranges, &cum, prev_max);
            assert!(
                out_y >= prev_y - 1e-5,
                "non-monotonic at step={step}: {prev_y} -> {out_y}"
            );
            prev_y = out_y;
        }
    }
}
