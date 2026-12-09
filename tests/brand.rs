//! FIT 마크(주황 동그라미 + 손글씨 fit) 그리기 테스트: 창·작업 표시줄·fit.exe 아이콘 픽셀이 마크 모양대로 나오는지,
//! 화면(SVG·index.html)과 같은 경로를 쓰는지 본다.

use fit::brand::{INK, MARK_PATH, ORANGE, mark_rgba, thicken_for};

fn pixel(rgba: &[u8], size: u32, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * size + x) * 4) as usize;
    [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
}

#[test]
fn 마크는_요청한_크기의_rgba_픽셀로_그려진다() {
    for size in [16, 32, 128] {
        assert_eq!(mark_rgba(size).len(), (size * size * 4) as usize, "{size}");
    }
}

#[test]
fn 동그라미_밖인_네_귀퉁이는_투명하다() {
    let size = 64;
    let rgba = mark_rgba(size);
    for (x, y) in [(0, 0), (size - 1, 0), (0, size - 1), (size - 1, size - 1)] {
        assert_eq!(pixel(&rgba, size, x, y)[3], 0, "({x}, {y})");
    }
}

#[test]
fn 동그라미_안은_주황이고_가로선_i점_f줄기는_글자색이다() {
    let size = 64;
    let rgba = mark_rgba(size);
    // 글자에서 떨어진 아래 가운데와 t 오른쪽 아래 빈자리: 주황
    for (x, y) in [(32, 56), (48, 40)] {
        let p = pixel(&rgba, size, x, y);
        assert_eq!(&p[..3], &ORANGE, "({x}, {y}) 주황 바탕");
        assert_eq!(p[3], 255);
    }
    // f와 t를 잇는 가로선 왼쪽 · i 점 · f 줄기: 글자색
    for (x, y) in [(16, 28), (36, 27), (24, 36)] {
        let p = pixel(&rgba, size, x, y);
        assert_eq!(&p[..3], &INK, "({x}, {y}) 글자");
        assert_eq!(p[3], 255);
    }
}

#[test]
fn 작은_아이콘일수록_글자를_두껍게_칠하고_큰_아이콘은_그대로다() {
    assert!(thicken_for(16) > thicken_for(32));
    assert!(thicken_for(32) > thicken_for(48));
    assert_eq!(thicken_for(72), 0.0);
    assert_eq!(thicken_for(256), 0.0);
    // 16px에서도 글자가 사라지지 않는다: 어두운 픽셀이 충분히 있다
    let size = 16;
    let rgba = mark_rgba(size);
    let dark = (0..size * size)
        .filter(|i| {
            let p = &rgba[(*i * 4) as usize..(*i * 4 + 4) as usize];
            p[3] > 0 && (p[0] as u32 + p[1] as u32 + p[2] as u32) < 300
        })
        .count();
    assert!(dark >= 20, "16px 어두운 픽셀 {dark}개");
}

#[test]
fn 화면의_svg와_index_html도_같은_마크_경로를_쓴다() {
    let svg = include_str!("../ui/brand/fit-mark.svg");
    assert!(
        svg.contains(MARK_PATH),
        "ui/brand/fit-mark.svg의 경로가 다르다"
    );
    let html = include_str!("../ui/index.html");
    assert_eq!(
        html.matches(MARK_PATH).count(),
        1,
        "ui/index.html에 마크 경로가 한 번 있어야 한다"
    );
}
