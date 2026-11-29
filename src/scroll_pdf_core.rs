//! Conservative, platform-independent overlap, sticky-bar, and pagination core for Scroll to PDF.
//! Only accept a unique, strongly matching forward displacement; never guess a seam.

use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Still,
    Forward { offset: usize, head: usize, foot: usize, drop_tail: usize },
    TailChanged { split: usize },
    Uncertain,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PushOutcome {
    Still,
    Advanced,
    Limit,
    Uncertain,
}

/// Classify change at a fixed position. This is only a gate for collecting
/// frames, not evidence that any two scrolling views overlap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stability {
    Identical,
    LocalChange,
    BroadChange,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StallEnd {
    NoMoreMovement,
    AlreadyAtBottom,
    NoMovementFromStart,
    StillLoading,
    ScrollBlocked,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollHint {
    pub scrollable: bool,
    pub percent: Option<f64>,
    pub view_size: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MonitorRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub dpi: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaneBoundsError {
    TooSmall,
    TooLarge,
    OverControls,
    NotOnOneDisplay,
}

fn margins(width: usize) -> (usize, usize) {
    let left = (width / 32).clamp(2, 12);
    let right = (width / 16).clamp(4, 24);
    (left, right)
}

#[derive(Clone, Copy)]
struct RowInfo {
    ink: bool,
    h_energy: usize,
}

fn row_infos(pixels: &[u8], width: usize) -> Vec<RowInfo> {
    let (left_m, right_m) = margins(width);
    let stride = width * 4;
    pixels
        .chunks_exact(stride)
        .map(|row| {
            let mut low = 255u8;
            let mut high = 0u8;
            let mut prev_y: Option<u8> = None;
            let mut h_energy = 0usize;
            for bgr in row[left_m * 4..(width - right_m) * 4].chunks_exact(4).step_by(2) {
                let y = ((bgr[0] as u16 + bgr[1] as u16 * 2 + bgr[2] as u16) / 4) as u8;
                low = low.min(y);
                high = high.max(y);
                if let Some(py) = prev_y {
                    if y.abs_diff(py) > 12 {
                        h_energy += 1;
                    }
                }
                prev_y = Some(y);
            }
            RowInfo { ink: high.saturating_sub(low) > 10, h_energy }
        })
        .collect()
}

#[derive(Clone, Copy)]
struct CellBox {
    dirty: bool,
    lo_x: usize,
    lo_y: usize,
    hi_x: usize,
    hi_y: usize,
}

impl Default for CellBox {
    fn default() -> Self {
        Self { dirty: false, lo_x: usize::MAX, lo_y: usize::MAX, hi_x: 0, hi_y: 0 }
    }
}

#[derive(Clone, Copy)]
struct ClusterBox {
    lo_x: usize,
    lo_y: usize,
    hi_x: usize,
    hi_y: usize,
}

const CELL: usize = 16;

fn classify_diff_clusters(
    anchor: &[u8],
    sample: &[u8],
    width: usize,
    height: usize,
    left_m: usize,
    right_m: usize,
    tol: u8,
) -> (usize, Vec<ClusterBox>, bool) {
    let stride = width * 4;
    let interior_w = width - left_m - right_m;
    let max_pixels = (interior_w * height / 40).clamp(1, 2_400);
    let max_rows = (height / 5).min(80).max(24);
    let cols = width.div_ceil(CELL);
    let rows_c = height.div_ceil(CELL);
    let mut cells = vec![CellBox::default(); cols * rows_c];
    let mut changed = 0usize;
    let mut changed_rows = 0usize;
    let keep = left_m * 4..(width - right_m) * 4;

    for (y, (a, b)) in anchor.chunks_exact(stride).zip(sample.chunks_exact(stride)).enumerate() {
        let sa = &a[keep.clone()];
        let sb = &b[keep.clone()];
        if sa == sb {
            continue;
        }
        let mut row_hit = false;
        for (i, (p, q)) in sa.chunks_exact(4).zip(sb.chunks_exact(4)).enumerate() {
            if p[0].abs_diff(q[0]) <= tol && p[1].abs_diff(q[1]) <= tol && p[2].abs_diff(q[2]) <= tol {
                continue;
            }
            changed += 1;
            row_hit = true;
            if changed > max_pixels {
                return (changed, Vec::new(), true);
            }
            let x = left_m + i;
            let idx = (y / CELL) * cols + (x / CELL);
            let c = &mut cells[idx];
            c.dirty = true;
            c.lo_x = c.lo_x.min(x);
            c.lo_y = c.lo_y.min(y);
            c.hi_x = c.hi_x.max(x);
            c.hi_y = c.hi_y.max(y);
        }
        if row_hit {
            changed_rows += 1;
            if changed_rows > max_rows {
                return (changed, Vec::new(), true);
            }
        }
    }

    if changed == 0 {
        return (0, Vec::new(), false);
    }

    let mut visited = vec![false; cols * rows_c];
    let mut clusters = Vec::new();
    let mut stack = Vec::new();
    for cy in 0..rows_c {
        for cx in 0..cols {
            let start = cy * cols + cx;
            if !cells[start].dirty || visited[start] {
                continue;
            }
            visited[start] = true;
            stack.push((cx, cy));
            let mut b = ClusterBox { lo_x: usize::MAX, lo_y: usize::MAX, hi_x: 0, hi_y: 0 };
            while let Some((x, y)) = stack.pop() {
                let c = cells[y * cols + x];
                b.lo_x = b.lo_x.min(c.lo_x);
                b.lo_y = b.lo_y.min(c.lo_y);
                b.hi_x = b.hi_x.max(c.hi_x);
                b.hi_y = b.hi_y.max(c.hi_y);
                for dy in -1isize..=1 {
                    for dx in -1isize..=1 {
                        if dx == 0 && dy == 0 {
                            continue;
                        }
                        let nx = x as isize + dx;
                        let ny = y as isize + dy;
                        if nx >= 0 && ny >= 0 && (nx as usize) < cols && (ny as usize) < rows_c {
                            let ni = ny as usize * cols + nx as usize;
                            if cells[ni].dirty && !visited[ni] {
                                visited[ni] = true;
                                stack.push((nx as usize, ny as usize));
                            }
                        }
                    }
                }
            }
            let bw = b.hi_x - b.lo_x + 1;
            let bh = b.hi_y - b.lo_y + 1;
            if bw > 80 || bh > 80 || bw >= width / 3 || bh >= height / 4 {
                return (changed, Vec::new(), true);
            }
            clusters.push(b);
            if clusters.len() > 2 {
                return (changed, Vec::new(), true);
            }
        }
    }

    (changed, clusters, false)
}

pub fn stability(anchor: &[u8], sample: &[u8], width: usize) -> Stability {
    let Some(stride) = width.checked_mul(4) else {
        return Stability::BroadChange;
    };
    let (left_m, right_m) = margins(width);
    if width < 24
        || width <= left_m + right_m
        || anchor.is_empty()
        || anchor.len() != sample.len()
        || !anchor.len().is_multiple_of(stride)
    {
        return Stability::BroadChange;
    }
    let height = anchor.len() / stride;
    let (changed, _, broad) = classify_diff_clusters(anchor, sample, width, height, left_m, right_m, 3);
    if broad {
        Stability::BroadChange
    } else if changed == 0 {
        Stability::Identical
    } else {
        Stability::LocalChange
    }
}

const PROFILE_BINS: usize = 24;

fn row_profiles(pixels: &[u8], width: usize, left_m: usize, right_m: usize) -> Vec<[i32; PROFILE_BINS]> {
    let stride = width * 4;
    let interior_w = (width - left_m - right_m).max(1);
    pixels
        .chunks_exact(stride)
        .map(|row| {
            let mut sum = [0i32; PROFILE_BINS];
            let mut cnt = [0i32; PROFILE_BINS];
            for (i, bgr) in row[left_m * 4..(width - right_m) * 4].chunks_exact(4).step_by(2).enumerate() {
                let x_rel = i * 2;
                let bin = (x_rel * PROFILE_BINS / interior_w).min(PROFILE_BINS - 1);
                sum[bin] += bgr[0] as i32 + 2 * bgr[1] as i32 + bgr[2] as i32;
                cnt[bin] += 1;
            }
            std::array::from_fn(|b| sum[b] / cnt[b].max(1))
        })
        .collect()
}

fn robust_profile_diff(a: &[i32; PROFILE_BINS], b: &[i32; PROFILE_BINS]) -> i32 {
    let mut diffs = [0i32; PROFILE_BINS];
    for i in 0..PROFILE_BINS {
        diffs[i] = (a[i] - b[i]).abs();
    }
    // Ignore the top 2 worst bins so a small blinking badge/caret does not skew coarse scoring.
    diffs.sort_unstable();
    diffs[..PROFILE_BINS - 2].iter().sum()
}

fn sticky_row_matches(a: &[u8], b: &[u8], width: usize, left_m: usize, right_m: usize) -> bool {
    const BLOCKS: usize = 16;
    let interior_w = (width - left_m - right_m).max(1);
    let mut sum_a = [[0i32; 3]; BLOCKS];
    let mut sum_b = [[0i32; 3]; BLOCKS];
    let mut cnt = [0i32; BLOCKS];
    let slice_a = &a[left_m * 4..(width - right_m) * 4];
    let slice_b = &b[left_m * 4..(width - right_m) * 4];
    for (i, (pa, pb)) in slice_a.chunks_exact(4).zip(slice_b.chunks_exact(4)).enumerate().step_by(2) {
        let blk = (i * BLOCKS / interior_w).min(BLOCKS - 1);
        for c in 0..3 {
            sum_a[blk][c] += pa[c] as i32;
            sum_b[blk][c] += pb[c] as i32;
        }
        cnt[blk] += 1;
    }
    let mut ok = 0usize;
    let mut total = 0usize;
    for blk in 0..BLOCKS {
        if cnt[blk] == 0 {
            continue;
        }
        total += 1;
        let same = (0..3).all(|c| ((sum_a[blk][c] - sum_b[blk][c]).abs() / cnt[blk]) <= 4);
        if same {
            ok += 1;
        }
    }
    total > 0 && ok * 100 >= total * 88
}

fn detect_sticky_bars(
    prev: &[u8],
    cur: &[u8],
    width: usize,
    height: usize,
    left_m: usize,
    right_m: usize,
    info_a: &[RowInfo],
) -> (usize, usize) {
    let stride = width * 4;
    let cap = height / 3;
    let mut head = 0usize;
    while head < cap && sticky_row_matches(&prev[head * stride..(head + 1) * stride], &cur[head * stride..(head + 1) * stride], width, left_m, right_m) {
        head += 1;
    }
    if info_a[..head].iter().filter(|r| r.ink).count() < 2 {
        head = 0;
    }

    let mut foot = 0usize;
    while foot < cap {
        let y = height - 1 - foot;
        if sticky_row_matches(&prev[y * stride..(y + 1) * stride], &cur[y * stride..(y + 1) * stride], width, left_m, right_m) {
            foot += 1;
        } else {
            break;
        }
    }
    if info_a[height - foot..].iter().filter(|r| r.ink).count() < 2 {
        foot = 0;
    }
    (head, foot)
}

fn verify_forward_with_tail(
    prev: &[u8],
    cur: &[u8],
    width: usize,
    height: usize,
    head: usize,
    foot: usize,
    offset: usize,
    info_a: &[RowInfo],
    info_b: &[RowInfo],
) -> Option<((usize, usize), usize)> {
    let (left_m, right_m) = margins(width);
    let stride = width * 4;
    let overlap = height.checked_sub(head + foot + offset)?;
    if overlap < 48 {
        return None;
    }
    let interior_w = width - left_m - right_m;
    let sampled_cols = interior_w.div_ceil(2);
    let cols = width.div_ceil(CELL);
    let rows_c = overlap.div_ceil(CELL);
    let mut cells = vec![CellBox::default(); cols * rows_c];
    let mut row_diffs = vec![0usize; overlap];
    let mut total_diff_px = 0usize;
    let keep = left_m * 4..(width - right_m) * 4;

    for y in 0..overlap {
        let ra = &prev[(head + offset + y) * stride..(head + offset + y + 1) * stride];
        let rb = &cur[(head + y) * stride..(head + y + 1) * stride];
        let sa = &ra[keep.clone()];
        let sb = &rb[keep.clone()];
        if sa == sb {
            continue;
        }
        let mut diffs = 0usize;
        for (i, (pa, pb)) in sa.chunks_exact(4).zip(sb.chunks_exact(4)).enumerate().step_by(2) {
            if pa[0].abs_diff(pb[0]) > 8 || pa[1].abs_diff(pb[1]) > 8 || pa[2].abs_diff(pb[2]) > 8 {
                diffs += 1;
                total_diff_px += 1;
                let x = left_m + i;
                let idx = (y / CELL) * cols + (x / CELL);
                let c = &mut cells[idx];
                c.dirty = true;
                c.lo_x = c.lo_x.min(x);
                c.lo_y = c.lo_y.min(y);
                c.hi_x = c.hi_x.max(x);
                c.hi_y = c.hi_y.max(y);
            }
        }
        row_diffs[y] = diffs;
    }

    // If differences are strictly confined to <= 2 small local animated clusters, exclude those clusters.
    let max_cluster_px = (sampled_cols * overlap / 20).clamp(1, 2_400);
    if total_diff_px > 0 && total_diff_px <= max_cluster_px {
        let mut visited = vec![false; cols * rows_c];
        let mut clusters = Vec::new();
        let mut stack = Vec::new();
        let mut ok = true;
        'outer: for cy in 0..rows_c {
            for cx in 0..cols {
                let start = cy * cols + cx;
                if !cells[start].dirty || visited[start] {
                    continue;
                }
                visited[start] = true;
                stack.push((cx, cy));
                let mut b = ClusterBox { lo_x: usize::MAX, lo_y: usize::MAX, hi_x: 0, hi_y: 0 };
                while let Some((x, y)) = stack.pop() {
                    let c = cells[y * cols + x];
                    b.lo_x = b.lo_x.min(c.lo_x);
                    b.lo_y = b.lo_y.min(c.lo_y);
                    b.hi_x = b.hi_x.max(c.hi_x);
                    b.hi_y = b.hi_y.max(c.hi_y);
                    for dy in -1isize..=1 {
                        for dx in -1isize..=1 {
                            if dx == 0 && dy == 0 {
                                continue;
                            }
                            let nx = x as isize + dx;
                            let ny = y as isize + dy;
                            if nx >= 0 && ny >= 0 && (nx as usize) < cols && (ny as usize) < rows_c {
                                let ni = ny as usize * cols + nx as usize;
                                if cells[ni].dirty && !visited[ni] {
                                    visited[ni] = true;
                                    stack.push((nx as usize, ny as usize));
                                }
                            }
                        }
                    }
                }
                let bw = b.hi_x - b.lo_x + 1;
                let bh = b.hi_y - b.lo_y + 1;
                if bw > 80 || bh > 80 || bw >= width / 3 || bh >= overlap / 4 || clusters.len() >= 2 {
                    ok = false;
                    break 'outer;
                }
                clusters.push(b);
            }
        }
        if ok && !clusters.is_empty() {
            for y in 0..overlap {
                if !clusters.iter().any(|b| y >= b.lo_y && y <= b.hi_y) {
                    continue;
                }
                let ra = &prev[(head + offset + y) * stride..(head + offset + y + 1) * stride];
                let rb = &cur[(head + y) * stride..(head + y + 1) * stride];
                let sa = &ra[keep.clone()];
                let sb = &rb[keep.clone()];
                let mut diffs = 0usize;
                for (i, (pa, pb)) in sa.chunks_exact(4).zip(sb.chunks_exact(4)).enumerate().step_by(2) {
                    let x = left_m + i;
                    if clusters.iter().any(|b| y >= b.lo_y && y <= b.hi_y && x >= b.lo_x && x <= b.hi_x) {
                        continue;
                    }
                    if pa[0].abs_diff(pb[0]) > 8 || pa[1].abs_diff(pb[1]) > 8 || pa[2].abs_diff(pb[2]) > 8 {
                        diffs += 1;
                    }
                }
                row_diffs[y] = diffs;
            }
        }
    }

    let mut informative = 0usize;
    let mut matched_inf = 0usize;
    let mut matched_all = 0usize;
    for y in 0..overlap {
        let same = row_diffs[y] * 100 <= sampled_cols * 3;
        matched_all += usize::from(same);
        if info_a[head + offset + y].ink || info_b[head + y].ink {
            informative += 1;
            matched_inf += usize::from(same);
        }
    }
    if informative >= 12 && matched_inf * 100 >= informative * 95 && matched_all * 100 >= overlap * 95 {
        return Some(((matched_inf * 10_000 / informative, matched_all * 10_000 / overlap), 0));
    }

    // Simultaneous scroll + bottom placeholder replacement (e.g., "Loading more..." replaced mid-scroll):
    // if no sticky footer, check if a contiguous top prefix >= 70% of overlap matches at >= 97%
    // while only the trailing <= 30% of overlap changed.
    if foot == 0 {
        let mut match_end = overlap;
        for y in (0..overlap).rev() {
            let same = row_diffs[y] * 100 <= sampled_cols * 3;
            if !same {
                match_end = y;
            } else {
                let clean_run = (0..=y).rev().take(12).filter(|&k| row_diffs[k] * 100 <= sampled_cols * 3).count();
                if clean_run >= 12 {
                    break;
                }
                match_end = y;
            }
        }
        let drop_tail = overlap.saturating_sub(match_end);
        if drop_tail >= 4 && match_end >= (overlap * 60 / 100).max(48) {
            let mut inf_p = 0usize;
            let mut minf_p = 0usize;
            let mut mall_p = 0usize;
            for y in 0..match_end {
                let same = row_diffs[y] * 100 <= sampled_cols * 3;
                mall_p += usize::from(same);
                if info_a[head + offset + y].ink || info_b[head + y].ink {
                    inf_p += 1;
                    minf_p += usize::from(same);
                }
            }
            if inf_p >= 12 && minf_p * 100 >= inf_p * 97 && mall_p * 100 >= match_end * 97 {
                return Some(((minf_p * 10_000 / inf_p, mall_p * 10_000 / match_end), drop_tail));
            }
        }
    }

    None
}

fn verify_forward(
    prev: &[u8],
    cur: &[u8],
    width: usize,
    height: usize,
    head: usize,
    foot: usize,
    offset: usize,
    info_a: &[RowInfo],
    info_b: &[RowInfo],
) -> Option<(usize, usize)> {
    verify_forward_with_tail(prev, cur, width, height, head, foot, offset, info_a, info_b)
        .filter(|&(_, drop_tail)| drop_tail == 0)
        .map(|(score, _)| score)
}

enum CandidateSearch {
    Match(usize, usize),
    Ambiguous,
    None,
}

fn search_offsets(
    prev: &[u8],
    cur: &[u8],
    width: usize,
    height: usize,
    head: usize,
    foot: usize,
    prof_a: &[[i32; PROFILE_BINS]],
    prof_b: &[[i32; PROFILE_BINS]],
    info_a: &[RowInfo],
    info_b: &[RowInfo],
) -> CandidateSearch {
    let Some(body_h) = height.checked_sub(head + foot) else {
        return CandidateSearch::None;
    };
    let min_overlap = (body_h / 4).max(48);
    if body_h <= min_overlap {
        return CandidateSearch::None;
    }
    let max_d = body_h - min_overlap;
    let mut errors = Vec::with_capacity(max_d + 1);
    errors.push(i64::MAX);
    let mut min_err = i64::MAX;
    for d in 1..=max_d {
        let overlap = body_h - d;
        let step = (overlap / 160).max(1);
        let mut sum = 0i64;
        let mut cnt = 0i64;
        for k in (0..overlap).step_by(step) {
            sum += robust_profile_diff(&prof_a[head + d + k], &prof_b[head + k]) as i64;
            cnt += 1;
        }
        let err = sum * 100 / cnt.max(1);
        min_err = min_err.min(err);
        errors.push(err);
    }

    let cutoff = min_err.saturating_mul(3).saturating_add(4_000);
    let mut candidates: Vec<(i64, usize)> = Vec::new();
    for d in 1..=max_d {
        let e = errors[d];
        if e > cutoff {
            continue;
        }
        let left_ok = d == 1 || e <= errors[d - 1];
        let right_ok = d == max_d || e <= errors[d + 1];
        if left_ok && right_ok {
            candidates.push((e, d));
        }
    }
    candidates.sort_unstable();
    // Deduplicate only within 2 rows when collecting many coarse minima; keep up to 48 for strict verification.
    let mut chosen = Vec::new();
    for (_, d) in candidates {
        if chosen.iter().all(|&c: &usize| c.abs_diff(d) >= 3) {
            chosen.push(d);
            if chosen.len() >= 48 {
                break;
            }
        }
    }
    // Always include the global minimum if not yet present.
    if let Some((d_min, _)) = errors.iter().enumerate().skip(1).min_by_key(|&(_, e)| *e) {
        if !chosen.contains(&d_min) {
            chosen.insert(0, d_min);
        }
    }

    let mut verified: Vec<((usize, usize), usize, usize)> = Vec::new();
    for d in &chosen {
        if let Some(score) = verify_forward(prev, cur, width, height, head, foot, *d, info_a, info_b) {
            verified.push((score, *d, 0));
        }
    }
    if verified.is_empty() && foot == 0 {
        for d in &chosen {
            if let Some((score, drop_tail)) = verify_forward_with_tail(prev, cur, width, height, head, foot, *d, info_a, info_b) {
                verified.push((score, *d, drop_tail));
            }
        }
    }
    if verified.is_empty() {
        return CandidateSearch::None;
    }
    verified.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let (_, best_d, best_drop) = verified[0];
    // Reject if another distinct offset (>= 6 rows away) also passes strict verification (repeated rows).
    if verified.iter().skip(1).any(|&(_, d2, _)| d2.abs_diff(best_d) >= 6) {
        return CandidateSearch::Ambiguous;
    }
    CandidateSearch::Match(best_d, best_drop)
}

fn find_tail_change(
    prev: &[u8],
    cur: &[u8],
    width: usize,
    height: usize,
    head: usize,
    info_a: &[RowInfo],
) -> Option<usize> {
    let (left_m, right_m) = margins(width);
    let stride = width * 4;
    let body_h = height.saturating_sub(head);
    if body_h < 64 {
        return None;
    }
    let min_prefix = head + (body_h / 3).max(48);
    // Find the lowest row `split` such that `head..split` is stable (Identical or LocalChange).
    // Step down until we hit a contiguous run of differing rows that isn't a small blink.
    let keep = left_m * 4..(width - right_m) * 4;
    let sampled_cols = (width - left_m - right_m).div_ceil(2);
    let mut row_bad = vec![false; height];
    for y in head..height {
        let sa = &prev[y * stride..(y + 1) * stride][keep.clone()];
        let sb = &cur[y * stride..(y + 1) * stride][keep.clone()];
        if sa == sb {
            continue;
        }
        let mut diffs = 0usize;
        for (pa, pb) in sa.chunks_exact(4).zip(sb.chunks_exact(4)).step_by(2) {
            if pa[0].abs_diff(pb[0]) > 6 || pa[1].abs_diff(pb[1]) > 6 || pa[2].abs_diff(pb[2]) > 6 {
                diffs += 1;
            }
        }
        row_bad[y] = diffs * 100 > sampled_cols * 3;
    }

    // Walk backward from bottom to find where the differing bottom tail starts,
    // tolerating small local blinks above it.
    let mut tail_start = height;
    for y in (head..height).rev() {
        if row_bad[y] {
            tail_start = y;
        } else {
            // Stop if we find a contiguous >= 12-row matching band above the changed tail.
            let clean_run = (head..=y).rev().take(12).filter(|&k| !row_bad[k]).count();
            if clean_run >= 12 {
                break;
            }
            tail_start = y;
        }
    }

    if tail_start < min_prefix || tail_start >= height.saturating_sub(8) {
        return None;
    }
    if info_a[head..tail_start].iter().filter(|r| r.ink).count() < 12 {
        return None;
    }
    let prefix_a = &prev[head * stride..tail_start * stride];
    let prefix_b = &cur[head * stride..tail_start * stride];
    if stability(prefix_a, prefix_b, width) == Stability::BroadChange {
        return None;
    }
    let tail_a = &prev[tail_start * stride..];
    let tail_b = &cur[tail_start * stride..];
    if stability(tail_a, tail_b, width) != Stability::BroadChange {
        return None;
    }
    Some(tail_start)
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn compare(previous: &[u8], current: &[u8], width: usize, height: usize) -> Step {
    compare_with_sticky(previous, current, width, height, 0, 0)
}

pub fn compare_with_sticky(
    previous: &[u8],
    current: &[u8],
    width: usize,
    height: usize,
    known_head: usize,
    known_foot: usize,
) -> Step {
    let sized = width.checked_mul(height).and_then(|n| n.checked_mul(4));
    let (left_m, right_m) = margins(width);
    if width < 24 || width <= left_m + right_m || height < 48 || sized != Some(previous.len()) || sized != Some(current.len()) {
        return Step::Uncertain;
    }
    if stability(previous, current, width) != Stability::BroadChange {
        return Step::Still;
    }

    let info_a = row_infos(previous, width);
    let info_b = row_infos(current, width);
    let prof_a = row_profiles(previous, width, left_m, right_m);
    let prof_b = row_profiles(current, width, left_m, right_m);

    let (det_head, det_foot) = detect_sticky_bars(previous, current, width, height, left_m, right_m, &info_a);
    let mut bar_candidates: Vec<(usize, usize)> = vec![(0, 0)];
    let mut push_bar = |h: usize, f: usize| {
        if h + f < height.saturating_sub(48) && !bar_candidates.contains(&(h, f)) {
            bar_candidates.push((h, f));
        }
    };
    if det_head > 0 || det_foot > 0 {
        push_bar(det_head, det_foot);
        if det_head > 0 && det_foot > 0 {
            push_bar(det_head, 0);
            push_bar(0, det_foot);
        }
    }
    if known_head > 0 || known_foot > 0 {
        push_bar(known_head, known_foot);
        if known_head > 0 {
            push_bar(known_head, det_foot);
        }
    }

    let mut saw_ambiguous = false;
    for &(head, foot) in &bar_candidates {
        match search_offsets(previous, current, width, height, head, foot, &prof_a, &prof_b, &info_a, &info_b) {
            CandidateSearch::Match(offset, drop_tail) => return Step::Forward { offset, head, foot, drop_tail },
            CandidateSearch::Ambiguous => {
                saw_ambiguous = true;
                break;
            }
            CandidateSearch::None => {}
        }
    }

    if !saw_ambiguous && known_head == 0 {
        // Fallback for sticky headers whose label/shadow subtly shifted on this scroll step:
        // search using the lower 2/3 of the pane, then locate the exact header cut `h_sticky`.
        let probe_head = (height / 3).min(height.saturating_sub(64));
        if probe_head > 0 {
            if let CandidateSearch::Match(d, drop_tail) = search_offsets(
                previous, current, width, height, probe_head, det_foot, &prof_a, &prof_b, &info_a, &info_b,
            ) {
                let stride = width * 4;
                let mut h_sticky = probe_head;
                while h_sticky > 0 {
                    let y = h_sticky - 1;
                    if sticky_row_matches(
                        &previous[(y + d) * stride..(y + d + 1) * stride],
                        &current[y * stride..(y + 1) * stride],
                        width,
                        left_m,
                        right_m,
                    ) {
                        h_sticky -= 1;
                    } else {
                        break;
                    }
                }
                let sticky_ratio_ok = h_sticky > 0 && {
                    let same_hdr = (0..h_sticky)
                        .filter(|&y| {
                            sticky_row_matches(
                                &previous[y * stride..(y + 1) * stride],
                                &current[y * stride..(y + 1) * stride],
                                width,
                                left_m,
                                right_m,
                            )
                        })
                        .count();
                    same_hdr * 100 >= h_sticky * 75
                };
                if sticky_ratio_ok
                    && h_sticky <= height / 3
                    && verify_forward_with_tail(previous, cur_or_ref(current), width, height, h_sticky, det_foot, d, &info_a, &info_b)
                        .is_some_and(|(_, dt)| dt == drop_tail)
                {
                    return Step::Forward { offset: d, head: h_sticky, foot: det_foot, drop_tail };
                }
            }
        }
    }

    if !saw_ambiguous {
        let tail_head = known_head.max(det_head);
        if let Some(split) = find_tail_change(previous, current, width, height, tail_head, &info_a) {
            return Step::TailChanged { split };
        }
    }

    Step::Uncertain
}

#[inline]
fn cur_or_ref(b: &[u8]) -> &[u8] {
    b
}

pub struct Stitcher {
    pub stitched: Vec<u8>,
    pub width: usize,
    pub frame_h: usize,
    pub total_h: usize,
    last: Vec<u8>,
    sticky_head: usize,
    sticky_foot: usize,
    max_rows: usize,
    max_pixels: usize,
}

impl Stitcher {
    pub fn new(initial: Vec<u8>, width: usize, height: usize, max_rows: usize, max_pixels: usize) -> Self {
        Self {
            stitched: initial.clone(),
            width,
            frame_h: height,
            total_h: height,
            last: initial,
            sticky_head: 0,
            sticky_foot: 0,
            max_rows,
            max_pixels,
        }
    }

    pub fn sticky_bars(&self) -> (usize, usize) {
        (self.sticky_head, self.sticky_foot)
    }

    pub fn push(&mut self, current: Vec<u8>) -> PushOutcome {
        let stride = self.width * 4;
        if current.len() != self.frame_h * stride {
            return PushOutcome::Uncertain;
        }
        match compare_with_sticky(&self.last, &current, self.width, self.frame_h, self.sticky_head, self.sticky_foot) {
            Step::Still => PushOutcome::Still,
            Step::Forward { offset, head, foot, drop_tail } => {
                let new_total = self.total_h + offset;
                if new_total > self.max_rows || new_total * self.width > self.max_pixels {
                    return PushOutcome::Limit;
                }
                let drop_foot = self.sticky_foot.max(foot);
                let drop_from_end = drop_foot + drop_tail;
                let keep = self.total_h.saturating_sub(drop_from_end);
                self.stitched.truncate(keep * stride);
                let src_start = self.frame_h.saturating_sub(drop_from_end + offset);
                self.stitched.extend_from_slice(&current[src_start * stride..]);
                self.total_h = self.stitched.len() / stride;
                self.sticky_head = self.sticky_head.max(head);
                self.sticky_foot = drop_foot;
                self.last = current;
                PushOutcome::Advanced
            }
            Step::TailChanged { split } => {
                let tail = self.frame_h.saturating_sub(split);
                let keep = self.total_h.saturating_sub(tail);
                self.stitched.truncate(keep * stride);
                self.stitched.extend_from_slice(&current[split * stride..]);
                self.total_h = self.stitched.len() / stride;
                self.last = current;
                PushOutcome::Advanced
            }
            Step::Uncertain => PushOutcome::Uncertain,
        }
    }
}

/// Letter pages with half-inch margins have a 540 × 720 pt content box.
/// Prefer quiet gutters, then quiet inter-line gaps inside bordered cards; do not omit rows.
pub fn page_ranges(pixels: &[u8], width: usize) -> Vec<Range<usize>> {
    if width < 24 || pixels.is_empty() || width.checked_mul(4).is_none_or(|n| !pixels.len().is_multiple_of(n)) {
        return Vec::new();
    }
    let infos = row_infos(pixels, width);
    let total = infos.len();
    let stride = width * 4;
    let (left_m, right_m) = margins(width);
    let mut v_energy = vec![0usize; total];
    let keep = left_m * 4..(width - right_m) * 4;
    for y in 1..total {
        let a = &pixels[(y - 1) * stride..y * stride][keep.clone()];
        let b = &pixels[y * stride..(y + 1) * stride][keep.clone()];
        if a == b {
            continue;
        }
        let mut diff = 0usize;
        for (pa, pb) in a.chunks_exact(4).zip(b.chunks_exact(4)).step_by(4) {
            if pa[0].abs_diff(pb[0]) > 10 || pa[1].abs_diff(pb[1]) > 10 || pa[2].abs_diff(pb[2]) > 10 {
                diff += 1;
            }
        }
        v_energy[y] = diff;
    }

    let max_rows = width * 4 / 3;
    let seek = (max_rows / 4).clamp(80, 450);
    let mut ranges = Vec::new();
    let mut start = 0usize;
    while start < total {
        let limit = (start + max_rows).min(total);
        let mut end = limit;
        if limit < total {
            let lo = limit.saturating_sub(seek).max(start + 16);
            // Tier 1: a >= 4-row quiet gutter (zero horizontal & vertical text energy).
            let mut found = None;
            for i in (lo..=limit).rev() {
                let win_lo = i.saturating_sub(4);
                let win_hi = (i + 4).min(total);
                if infos[win_lo..win_hi].iter().all(|r| !r.ink && r.h_energy == 0)
                    && v_energy[win_lo..win_hi].iter().all(|&v| v == 0)
                {
                    found = Some(i);
                    break;
                }
            }
            // Tier 2: a >= 3-row quiet inter-line gap inside bordered cards/bubbles
            // (vertical border pixels stay constant so v_energy == 0 and h_energy <= 2).
            if found.is_none() {
                for i in (lo..=limit).rev() {
                    let win_lo = i.saturating_sub(3);
                    let win_hi = (i + 3).min(total);
                    if infos[win_lo..win_hi].iter().all(|r| r.h_energy <= 2)
                        && v_energy[win_lo..win_hi].iter().all(|&v| v <= 1)
                    {
                        found = Some(i);
                        break;
                    }
                }
            }
            // Tier 3: lowest combined energy row inside the search window.
            if found.is_none() {
                let mut best_i = limit;
                let mut best_score = usize::MAX;
                for i in (lo..=limit).rev() {
                    let win_lo = i.saturating_sub(2);
                    let win_hi = (i + 2).min(total);
                    let score: usize = (win_lo..win_hi)
                        .map(|y| infos[y].h_energy * 2 + v_energy[y] * 3)
                        .sum();
                    if score < best_score {
                        best_score = score;
                        best_i = i;
                    }
                }
                found = Some(best_i);
            }
            if let Some(i) = found {
                end = i.max(start + 1).min(limit);
            }
        }
        ranges.push(start..end);
        start = end;
    }
    ranges
}

pub fn classify_stall_end(moved: bool, hint: Option<ScrollHint>, still_loading: bool) -> StallEnd {
    if still_loading {
        return StallEnd::StillLoading;
    }
    if let Some(h) = hint {
        if h.scrollable {
            if let Some(pct) = h.percent {
                if pct < 98.0 {
                    return if moved { StallEnd::ScrollBlocked } else { StallEnd::NoMovementFromStart };
                }
                if !moved && pct >= 98.5 {
                    return StallEnd::AlreadyAtBottom;
                }
            }
        } else if !moved {
            return StallEnd::NoMovementFromStart;
        }
    }
    if moved {
        StallEnd::NoMoreMovement
    } else {
        StallEnd::NoMovementFromStart
    }
}

pub fn valid_pane_in_monitors(
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    controls: (i32, i32, i32, i32),
    monitors: &[MonitorRect],
    max_frame_pixels: i64,
) -> Result<(), PaneBoundsError> {
    let (w, h) = (right - left, bottom - top);
    if w < 120 || h < 200 {
        return Err(PaneBoundsError::TooSmall);
    }
    if i64::from(w) * i64::from(h) > max_frame_pixels {
        return Err(PaneBoundsError::TooLarge);
    }
    let il = left.max(controls.0);
    let it = top.max(controls.1);
    let ir = right.min(controls.2);
    let ib = bottom.min(controls.3);
    if ir > il && ib > it {
        return Err(PaneBoundsError::OverControls);
    }
    let Some(mon) = monitors.iter().find(|m| left >= m.left && right <= m.right && top >= m.top && bottom <= m.bottom) else {
        return Err(PaneBoundsError::NotOnOneDisplay);
    };
    let (mw, mh) = (mon.right - mon.left, mon.bottom - mon.top);
    if w >= mw - 16 && h >= mh - 16 {
        return Err(PaneBoundsError::TooLarge);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn passage(width: usize, height: usize) -> Vec<u8> {
        let mut out = vec![255; width * height * 4];
        for y in 0..height {
            if y % 31 < 20 {
                for x in 0..width {
                    let v = if (x * 19 ^ y * 71 ^ x * y * 7) % 91 < 32 { 10 } else { 248 };
                    let i = (y * width + x) * 4;
                    out[i..i + 3].fill(v);
                }
            }
        }
        out
    }

    fn paint_box(buf: &mut [u8], width: usize, x0: usize, y0: usize, x1: usize, y1: usize, val: u8) {
        for y in y0..y1 {
            for x in x0..x1 {
                let i = (y * width + x) * 4;
                buf[i..i + 3].fill(val);
            }
        }
    }

    #[test]
    fn joins_distinct_overlapping_frames_from_arbitrary_start() {
        let (w, h) = (96, 150);
        let all = passage(w, 510);
        let stride = w * 4;
        let view = |top| &all[top * stride..(top + h) * stride];
        let offsets = [41, 114, 192, 211, 263];
        let mut result = view(offsets[0]).to_vec();
        for pair in offsets.windows(2) {
            let d = pair[1] - pair[0];
            assert_eq!(compare(view(pair[0]), view(pair[1]), w, h), Step::Forward { offset: d, head: 0, foot: 0, drop_tail: 0 });
            result.extend_from_slice(&view(pair[1])[(h - d) * stride..]);
        }
        assert_eq!(result, all[offsets[0] * stride..(offsets[4] + h) * stride]);
    }

    #[test]
    fn unchanged_ignores_moving_scrollbar_and_unrelated_frames_stop() {
        let (w, h) = (96, 150);
        let all = passage(w, 510);
        let first = &all[..w * h * 4];
        let mut scrollbar = first.to_vec();
        for row in scrollbar.chunks_exact_mut(w * 4) {
            row[w * 4 - 8..].fill(0);
        }
        assert_eq!(stability(first, &scrollbar, w), Stability::Identical);
        assert_eq!(compare(first, &scrollbar, w, h), Step::Still);
        assert_eq!(compare(first, &all[w * 190 * 4..w * 340 * 4], w, h), Step::Uncertain);
    }

    #[test]
    fn tolerates_hidpi_blinking_caret_and_badge_but_rejects_scroll_or_scatter() {
        let (w, h) = (320, 420);
        let all = passage(w, h + 60);
        let a = &all[..w * h * 4];
        let mut b = a.to_vec();
        // Blinking caret at 200% DPI (4x56 px) + pulsing status badge (18x18 px).
        paint_box(&mut b, w, 48, 40, 52, 96, 120);
        paint_box(&mut b, w, 240, 260, 258, 278, 90);
        assert_eq!(stability(a, &b, w), Stability::LocalChange);
        assert_eq!(compare(a, &b, w, h), Step::Still);

        // A 1 px scroll shift must never pass as LocalChange.
        assert_eq!(stability(a, &all[w * 4..(h + 1) * w * 4], w), Stability::BroadChange);

        // 3 separate changed regions must be BroadChange.
        paint_box(&mut b, w, 120, 150, 130, 160, 100);
        assert_eq!(stability(a, &b, w), Stability::BroadChange);

        // Blinking element inside the overlap region during a forward scroll still stitches accurately.
        let mut cur = all[60 * w * 4..(h + 60) * w * 4].to_vec();
        paint_box(&mut cur, w, 50, 90, 54, 140, 135);
        assert_eq!(compare(a, &cur, w, h), Step::Forward { offset: 60, head: 0, foot: 0, drop_tail: 0 });

        // Two blinking clusters sharing the same Y rows inside overlap also stitch accurately.
        let mut cur2 = all[60 * w * 4..(h + 60) * w * 4].to_vec();
        paint_box(&mut cur2, w, 40, 95, 76, 135, 135);
        paint_box(&mut cur2, w, 210, 95, 246, 135, 95);
        assert_eq!(compare(a, &cur2, w, h), Step::Forward { offset: 60, head: 0, foot: 0, drop_tail: 0 });
    }

    #[test]
    fn sticky_header_and_footer_appear_once_in_order() {
        let (w, h) = (200, 240);
        let all = passage(w, 600);
        let stride = w * 4;
        let make_bar = |seed: u8| {
            let mut bar = vec![235u8; w * 36 * 4];
            for y in 8..28 {
                for x in 20..w - 20 {
                    if (x * 13 + y * 7 + seed as usize) % 11 < 4 {
                        let i = (y * w + x) * 4;
                        bar[i..i + 3].fill(seed);
                    }
                }
            }
            bar
        };
        let hdr = make_bar(20);
        let ftr = make_bar(60);
        let body_h = h - 36 - 36;
        let shot = |top: usize| {
            let mut f = Vec::with_capacity(h * stride);
            f.extend_from_slice(&hdr);
            f.extend_from_slice(&all[(36 + top) * stride..(36 + top + body_h) * stride]);
            f.extend_from_slice(&ftr);
            f
        };

        let mut st = Stitcher::new(shot(0), w, h, 10_000, 10_000_000);
        for top in [70, 150, 240, 320] {
            assert_eq!(st.push(shot(top)), PushOutcome::Advanced, "at {top}");
        }
        assert_eq!(st.sticky_bars(), (36, 36));
        assert_eq!(st.total_h, 36 + 320 + body_h + 36);
        assert_eq!(&st.stitched[..36 * stride], &hdr[..]);
        assert_eq!(&st.stitched[36 * stride..(st.total_h - 36) * stride], &all[36 * stride..(36 + 320 + body_h) * stride]);
        assert_eq!(&st.stitched[(st.total_h - 36) * stride..], &ftr[..]);
    }

    #[test]
    fn delayed_in_place_tail_load_replaces_placeholder_and_continues() {
        let (w, h) = (200, 240);
        let stride = w * 4;
        let mut before_all = passage(w, 400);
        // Bottom 70 rows in `before_all` (from 170..240 in frame at top=60 -> 230..300) hold a placeholder.
        let mut real_all = before_all.clone();
        paint_box(&mut before_all, w, 20, 240, 180, 290, 200);
        let real_tail = passage(w, 260);
        real_all[230 * stride..400 * stride].copy_from_slice(&real_tail[..170 * stride]);

        let view = |src: &[u8], top: usize| src[top * stride..(top + h) * stride].to_vec();
        let mut st = Stitcher::new(view(&before_all, 0), w, h, 10_000, 10_000_000);
        assert_eq!(st.push(view(&before_all, 60)), PushOutcome::Advanced);
        // In-place tail replacement at same scroll position (top = 60, rows 0..170 match, 170..240 replaced).
        assert_eq!(st.push(view(&real_all, 60)), PushOutcome::Advanced);
        // Then scrolling further down continues seamlessly!
        assert_eq!(st.push(view(&real_all, 140)), PushOutcome::Advanced);
        assert_eq!(st.total_h, 380);
        assert_eq!(&st.stitched[..], &real_all[..380 * stride]);

        // Also when scrolling forward simultaneously replaces a bottom placeholder in prev.
        let mut st2 = Stitcher::new(view(&before_all, 0), w, h, 10_000, 10_000_000);
        assert_eq!(st2.push(view(&before_all, 60)), PushOutcome::Advanced);
        assert_eq!(st2.push(view(&real_all, 90)), PushOutcome::Advanced);
        assert_eq!(st2.push(view(&real_all, 140)), PushOutcome::Advanced);
        assert_eq!(st2.total_h, 380);
        assert_eq!(&st2.stitched[..], &real_all[..380 * stride]);
    }

    #[test]
    fn ambiguous_repeated_rows_are_not_stitched() {
        let w = 96;
        let h = 150;
        let mut strip = passage(w, 32);
        strip.resize(w * 32 * 4, 255);
        let repeated = strip.repeat(12);
        let stride = w * 4;
        assert_eq!(
            compare(&repeated[..h * stride], &repeated[7 * stride..(h + 7) * stride], w, h),
            Step::Uncertain
        );
    }

    #[test]
    fn pages_avoid_cutting_bordered_cards_mid_line_and_cover_every_row() {
        let (w, h) = (360, 1600);
        let mut buf = vec![255u8; w * h * 4];
        // Bordered cards with a gap inside each card between title and body.
        for card in 0..14 {
            let y0 = 20 + card * 112;
            // Card 1px border on left & right & top & bottom.
            paint_box(&mut buf, w, 30, y0, 330, y0 + 1, 180);
            paint_box(&mut buf, w, 30, y0 + 96, 330, y0 + 97, 180);
            paint_box(&mut buf, w, 30, y0, 31, y0 + 97, 180);
            paint_box(&mut buf, w, 329, y0, 330, y0 + 97, 180);
            // Title text band y0+12..y0+30, blank gap y0+30..y0+48, body text band y0+48..y0+80.
            for y in (y0 + 12)..(y0 + 30) {
                for x in 50..260 {
                    if (x * 13 + y * 7) % 5 == 0 {
                        paint_box(&mut buf, w, x, y, x + 1, y + 1, 20);
                    }
                }
            }
            for y in (y0 + 48)..(y0 + 80) {
                for x in 50..300 {
                    if (x * 17 + y * 11) % 5 == 0 {
                        paint_box(&mut buf, w, x, y, x + 1, y + 1, 20);
                    }
                }
            }
        }
        let ranges = page_ranges(&buf, w);
        assert_eq!(ranges[0].start, 0);
        assert_eq!(ranges.last().unwrap().end, h);
        assert!(ranges.iter().all(|r| !r.is_empty() && r.len() <= w * 4 / 3));
        assert!(ranges.windows(2).all(|p| p[0].end == p[1].start));
        // None of the page boundaries should land inside a card's title or body text rows.
        for r in &ranges[..ranges.len() - 1] {
            let cut = r.end;
            if cut >= 20 && cut < 20 + 14 * 112 {
                let in_card = (cut - 20) % 112;
                assert!(
                    !(12..30).contains(&in_card) && !(48..80).contains(&in_card),
                    "cut {cut} sliced through text at card offset {in_card}"
                );
            }
        }
    }

    #[test]
    fn stall_end_distinguishes_bottom_nonscrollable_loading_and_blocked() {
        let at_bottom = Some(ScrollHint { scrollable: true, percent: Some(99.8), view_size: Some(25.0) });
        let mid_scroll = Some(ScrollHint { scrollable: true, percent: Some(42.0), view_size: Some(25.0) });
        let not_scroll = Some(ScrollHint { scrollable: false, percent: Some(-1.0), view_size: Some(100.0) });

        assert_eq!(classify_stall_end(false, at_bottom, false), StallEnd::AlreadyAtBottom);
        assert_eq!(classify_stall_end(true, at_bottom, false), StallEnd::NoMoreMovement);
        assert_eq!(classify_stall_end(false, mid_scroll, false), StallEnd::NoMovementFromStart);
        assert_eq!(classify_stall_end(true, mid_scroll, false), StallEnd::ScrollBlocked);
        assert_eq!(classify_stall_end(false, not_scroll, false), StallEnd::NoMovementFromStart);
        assert_eq!(classify_stall_end(true, at_bottom, true), StallEnd::StillLoading);
        assert_eq!(classify_stall_end(false, None, false), StallEnd::NoMovementFromStart);
        assert_eq!(classify_stall_end(true, None, false), StallEnd::NoMoreMovement);
    }

    #[test]
    fn valid_pane_handles_left_negative_monitor_and_mixed_dpi() {
        let mons = [
            MonitorRect { left: 0, top: 0, right: 2560, bottom: 1440, dpi: 144 },
            MonitorRect { left: -1920, top: 0, right: 0, bottom: 1080, dpi: 96 },
        ];
        // Valid pane entirely on left negative-X monitor.
        assert_eq!(
            valid_pane_in_monitors(-1500, 120, -700, 920, (1100, 0, 1460, 12), &mons, 6_500_000),
            Ok(())
        );
        // Full left monitor rejected as too large.
        assert_eq!(
            valid_pane_in_monitors(-1920, 0, 0, 1080, (1100, 0, 1460, 12), &mons, 6_500_000),
            Err(PaneBoundsError::TooLarge)
        );
        // Crossing boundary x=0 rejected.
        assert_eq!(
            valid_pane_in_monitors(-300, 100, 300, 800, (1100, 0, 1460, 12), &mons, 6_500_000),
            Err(PaneBoundsError::NotOnOneDisplay)
        );
    }
}
