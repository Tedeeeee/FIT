//! FIT 마크: 주황 동그라미 안에 손글씨 `fit` (f와 t를 한 번에 긋는 가로선, i 점).
//! - 창 제목줄·작업 표시줄·`fit.exe` 아이콘을 그림 파일이나 이미지 라이브러리 없이 코드로 그린다.
//! - 글자 모양은 `ui/brand/fit-mark.path` 하나(64×64 좌표의 SVG 경로, `M`·`C`·`Z`만)를 화면과 함께 쓴다.
//!   `ui/brand/fit-mark.svg`와 `ui/index.html`에도 같은 경로가 들어 있고, 테스트가 셋이 같은지 확인한다.
//!   경로는 Antigravity가 그린 로고 그림에서 글자 경계선을 따서 만들었다.
//! - 글자 안쪽은 짝홀 규칙(even-odd)으로 칠한다.
//! - 작은 아이콘에서는 획이 1픽셀보다 가늘어져 흐려지므로, 크기가 작을수록 글자를 조금 두껍게 칠한다 (`thicken_for`).
//! - 가장자리가 계단처럼 보이지 않게 한 픽셀을 4×4로 나눠 칠한 뒤 평균을 낸다.

/// 동그라미 색 (`#F28C38`, 화면의 `--acc`)
pub const ORANGE: [u8; 3] = [0xF2, 0x8C, 0x38];
/// 글자 색 (`#1D1006`)
pub const INK: [u8; 3] = [0x1D, 0x10, 0x06];
/// 글자 모양: 64×64 좌표의 SVG 경로
pub const MARK_PATH: &str = include_str!("../ui/brand/fit-mark.path");

const SUPERSAMPLE: u32 = 4;
const CURVE_STEPS: usize = 8;

type Point = (f32, f32);

/// 이 크기에서 글자를 바깥으로 얼마나 넓혀 칠할지 (64×64 좌표 기준). 72px 이상은 그대로.
pub fn thicken_for(size: u32) -> f32 {
    (0.9 - size as f32 / 80.0).max(0.0)
}

/// `size`×`size` 크기의 마크를 RGBA(픽셀마다 4바이트, 투명 배경)로 그린다.
pub fn mark_rgba(size: u32) -> Vec<u8> {
    let edges = glyph_edges();
    let scale = 64.0 / size as f32;
    let step = 1.0 / SUPERSAMPLE as f32;
    let samples = (SUPERSAMPLE * SUPERSAMPLE) as f32;
    let grow = thicken_for(size);
    let mut rgba = Vec::with_capacity((size * size * 4) as usize);
    // 픽셀 줄마다, 한 픽셀을 나눈 가로줄(sub-row)별로 글자 안쪽 구간을 먼저 구한다.
    let mut rows: Vec<RowSpans> = Vec::with_capacity(SUPERSAMPLE as usize);
    for y in 0..size {
        rows.clear();
        for sy in 0..SUPERSAMPLE {
            let py = (y as f32 + (sy as f32 + 0.5) * step) * scale;
            rows.push(RowSpans::new(&edges, py, grow));
        }
        for x in 0..size {
            // 칠한 색을 투명도와 곱한 값으로 모았다가 마지막에 나눈다 (가장자리 색이 어두워지지 않게).
            let mut sum = [0.0f32; 4];
            for (sy, row) in rows.iter().enumerate() {
                let py = (y as f32 + (sy as f32 + 0.5) * step) * scale;
                for sx in 0..SUPERSAMPLE {
                    let px = (x as f32 + (sx as f32 + 0.5) * step) * scale;
                    let (dx, dy) = (px - 32.0, py - 32.0);
                    if dx * dx + dy * dy > 32.0 * 32.0 {
                        continue;
                    }
                    let color = if row.is_ink(px, py, grow) {
                        INK
                    } else {
                        ORANGE
                    };
                    sum[0] += color[0] as f32;
                    sum[1] += color[1] as f32;
                    sum[2] += color[2] as f32;
                    sum[3] += 1.0;
                }
            }
            if sum[3] == 0.0 {
                rgba.extend_from_slice(&[0, 0, 0, 0]);
            } else {
                let alpha = sum[3] / samples;
                rgba.extend_from_slice(&[
                    (sum[0] / sum[3]).round() as u8,
                    (sum[1] / sum[3]).round() as u8,
                    (sum[2] / sum[3]).round() as u8,
                    (alpha * 255.0).round() as u8,
                ]);
            }
        }
    }
    rgba
}

/// 가로줄 하나에서 글자 안쪽 구간(짝홀 규칙의 교차점들)과, 두껍게 칠할 때 거리를 잴 가까운 선분들.
struct RowSpans<'a> {
    crossings: Vec<f32>,
    near: Vec<&'a (Point, Point)>,
}

impl<'a> RowSpans<'a> {
    fn new(edges: &'a [(Point, Point)], py: f32, grow: f32) -> Self {
        let mut crossings: Vec<f32> = edges
            .iter()
            .filter(|(a, b)| (a.1 <= py && py < b.1) || (b.1 <= py && py < a.1))
            .map(|(a, b)| a.0 + (py - a.1) * (b.0 - a.0) / (b.1 - a.1))
            .collect();
        crossings.sort_by(f32::total_cmp);
        let near = if grow > 0.0 {
            edges
                .iter()
                .filter(|(a, b)| a.1.min(b.1) - grow <= py && py <= a.1.max(b.1) + grow)
                .collect()
        } else {
            Vec::new()
        };
        Self { crossings, near }
    }

    fn is_ink(&self, px: f32, py: f32, grow: f32) -> bool {
        // 왼쪽에 있는 교차점 수가 홀수면 안쪽
        let left = self.crossings.partition_point(|&c| c < px);
        if left % 2 == 1 {
            return true;
        }
        grow > 0.0
            && self.near.iter().any(|&&(a, b)| {
                a.0.min(b.0) - grow <= px
                    && px <= a.0.max(b.0) + grow
                    && distance_to_segment((px, py), a, b) <= grow
            })
    }
}

/// `MARK_PATH`를 잘게 나눈 닫힌 다각형들의 변.
fn glyph_edges() -> Vec<(Point, Point)> {
    let mut edges = Vec::new();
    for poly in parse_path(MARK_PATH) {
        for i in 0..poly.len() {
            edges.push((poly[i], poly[(i + 1) % poly.len()]));
        }
    }
    edges
}

/// SVG 경로(`M x y`, `C x1 y1 x2 y2 x y`, `Z`, 절대 좌표만)를 다각형 점 목록으로.
fn parse_path(d: &str) -> Vec<Vec<Point>> {
    // 명령 하나가 끝날 때 모은 숫자로 점을 만든다.
    fn flush(command: char, numbers: &mut Vec<f32>, current: &mut Vec<Point>) {
        match command {
            'M' if numbers.len() >= 2 => {
                current.clear();
                current.push((numbers[0], numbers[1]));
            }
            'C' => {
                for c in numbers.as_chunks::<6>().0 {
                    let p0 = *current.last().unwrap_or(&(c[4], c[5]));
                    let points = cubic(p0, (c[0], c[1]), (c[2], c[3]), (c[4], c[5]));
                    current.extend(points.into_iter().skip(1));
                }
            }
            _ => {}
        }
        numbers.clear();
    }
    let mut polys = Vec::new();
    let mut current: Vec<Point> = Vec::new();
    let mut command = ' ';
    let mut numbers: Vec<f32> = Vec::new();
    let mut token = String::new();
    for ch in d.chars().chain(std::iter::once(' ')) {
        if ch.is_ascii_digit() || ch == '.' || (ch == '-' && token.is_empty()) {
            token.push(ch);
            continue;
        }
        if !token.is_empty() {
            if let Ok(v) = token.parse() {
                numbers.push(v);
            }
            token.clear();
        }
        if ch == '-' {
            token.push(ch);
        } else if ch.is_ascii_alphabetic() {
            flush(command, &mut numbers, &mut current);
            command = ch;
            if ch == 'Z' || ch == 'z' {
                if current.len() > 2 {
                    polys.push(std::mem::take(&mut current));
                }
                current.clear();
            }
        }
    }
    flush(command, &mut numbers, &mut current);
    if current.len() > 2 {
        polys.push(current);
    }
    polys
}

/// 3차 베지어 곡선을 잘게 나눈 점들 (처음과 끝 포함)
fn cubic(p0: Point, p1: Point, p2: Point, p3: Point) -> Vec<Point> {
    (0..=CURVE_STEPS)
        .map(|i| {
            let t = i as f32 / CURVE_STEPS as f32;
            let u = 1.0 - t;
            let (a, b, c, d) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
            (
                a * p0.0 + b * p1.0 + c * p2.0 + d * p3.0,
                a * p0.1 + b * p1.1 + c * p2.1 + d * p3.1,
            )
        })
        .collect()
}

fn distance_to_segment(p: Point, a: Point, b: Point) -> f32 {
    let (abx, aby) = (b.0 - a.0, b.1 - a.1);
    let length_sq = abx * abx + aby * aby;
    let t = if length_sq == 0.0 {
        0.0
    } else {
        (((p.0 - a.0) * abx + (p.1 - a.1) * aby) / length_sq).clamp(0.0, 1.0)
    };
    let (cx, cy) = (a.0 + t * abx, a.1 + t * aby);
    ((p.0 - cx).powi(2) + (p.1 - cy).powi(2)).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 경로는_닫힌_고리_세_개다() {
        // f와 왼쪽 가로선 · i와 t와 오른쪽 가로선 · i 점
        assert_eq!(parse_path(MARK_PATH).len(), 3);
    }
}
