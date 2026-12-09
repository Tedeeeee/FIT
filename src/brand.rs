//! FIT 마크: 주황 동그라미 가운데에 ƒ.
//! - 창 제목줄·작업 표시줄 아이콘을 그림 파일이나 이미지 라이브러리 없이 코드로 그린다.
//! - 모양은 `ui/brand/fit-mark.svg`(화면 사이드바·탭 아이콘)와 같은 64×64 좌표를 쓴다. 한쪽을 고치면 다른 쪽도 고친다.
//! - 가장자리가 계단처럼 보이지 않게 한 픽셀을 4×4로 나눠 칠한 뒤 평균을 낸다.

/// 동그라미 색 (`#F28C38`, 화면의 `--acc`)
pub const ORANGE: [u8; 3] = [0xF2, 0x8C, 0x38];
/// ƒ 선 색 (`#1D1006`)
pub const INK: [u8; 3] = [0x1D, 0x10, 0x06];

/// 64×64 좌표 기준 선 굵기
const STROKE_WIDTH: f32 = 6.5;
const SUPERSAMPLE: u32 = 4;
const CURVE_STEPS: usize = 24;

type Point = (f32, f32);

/// `size`×`size` 크기의 마크를 RGBA(픽셀마다 4바이트, 투명 배경)로 그린다.
pub fn mark_rgba(size: u32) -> Vec<u8> {
    let segments = glyph_segments();
    let scale = 64.0 / size as f32;
    let step = 1.0 / SUPERSAMPLE as f32;
    let samples = (SUPERSAMPLE * SUPERSAMPLE) as f32;
    let mut rgba = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            // 칠한 색을 투명도와 곱한 값으로 모았다가 마지막에 나눈다 (가장자리 색이 어두워지지 않게).
            let mut sum = [0.0f32; 4];
            for sy in 0..SUPERSAMPLE {
                for sx in 0..SUPERSAMPLE {
                    let px = (x as f32 + (sx as f32 + 0.5) * step) * scale;
                    let py = (y as f32 + (sy as f32 + 0.5) * step) * scale;
                    if let Some(color) = color_at((px, py), &segments) {
                        sum[0] += color[0] as f32;
                        sum[1] += color[1] as f32;
                        sum[2] += color[2] as f32;
                        sum[3] += 1.0;
                    }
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

/// 64×64 좌표의 한 점이 무슨 색인지. 동그라미 밖이면 None.
fn color_at(p: Point, segments: &[(Point, Point)]) -> Option<[u8; 3]> {
    let (dx, dy) = (p.0 - 32.0, p.1 - 32.0);
    if dx * dx + dy * dy > 32.0 * 32.0 {
        return None;
    }
    let half = STROKE_WIDTH / 2.0;
    let on_glyph = segments
        .iter()
        .any(|&(a, b)| distance_to_segment(p, a, b) <= half);
    Some(if on_glyph { INK } else { ORANGE })
}

/// ƒ를 이루는 짧은 선분들. SVG 경로와 같은 모양이다.
/// - 줄기: `M41.5 16.5 C38.5 12.5 32.5 13 31 20 L28.5 43 C27.8 50 22.5 52 19 48.5`
/// - 가로줄: `M22.5 29 H39.5`
fn glyph_segments() -> Vec<(Point, Point)> {
    let mut stem = cubic((41.5, 16.5), (38.5, 12.5), (32.5, 13.0), (31.0, 20.0));
    stem.push((28.5, 43.0));
    stem.extend(
        cubic((28.5, 43.0), (27.8, 50.0), (22.5, 52.0), (19.0, 48.5))
            .into_iter()
            .skip(1),
    );
    let mut segments: Vec<(Point, Point)> = stem.windows(2).map(|w| (w[0], w[1])).collect();
    segments.push(((22.5, 29.0), (39.5, 29.0)));
    segments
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
