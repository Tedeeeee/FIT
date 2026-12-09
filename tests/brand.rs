//! FIT 마크(주황 동그라미 + ƒ) 그리기 테스트: 창·작업 표시줄 아이콘으로 쓰는 픽셀이 마크 모양대로 나오는지 본다.

use fit::brand::{INK, ORANGE, mark_rgba};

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
fn 동그라미_안은_주황이고_가운데_글자의_줄기와_가로줄은_검정이다() {
    let size = 64;
    let rgba = mark_rgba(size);
    // ƒ에서 떨어진 오른쪽 아래 빈자리: 주황
    let orange = pixel(&rgba, size, 48, 44);
    assert_eq!(&orange[..3], &ORANGE, "주황 바탕");
    assert_eq!(orange[3], 255);
    // 줄기 가운데(y=36 근처 x≈29)와 가로줄(y=29, x=36): 검정
    for (x, y) in [(29, 36), (36, 29)] {
        let ink = pixel(&rgba, size, x, y);
        assert_eq!(&ink[..3], &INK, "({x}, {y})");
        assert_eq!(ink[3], 255, "({x}, {y})");
    }
}
