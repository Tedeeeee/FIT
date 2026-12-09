//! 빌드 스크립트: Windows에서 `fit.exe` 파일 아이콘(탐색기·바로가기·고정한 작업 표시줄)을 FIT 마크로 넣는다.
//! - 마크 픽셀은 `src/brand.rs`를 그대로 가져와 그린다. 화면·창 아이콘과 같은 모양이고, 그림 파일을 따로 두지 않는다.
//! - 여러 크기를 담은 .ico를 `OUT_DIR`에 만들고, `winresource`로 실행 파일 리소스에 넣는다.
//! - 리소스 컴파일러(rc.exe)를 못 찾는 등 실패해도 빌드는 멈추지 않고 경고만 남긴다 (아이콘만 기본 아이콘).

#[path = "src/brand.rs"]
#[allow(dead_code)]
mod brand;

use std::env;
use std::path::PathBuf;

/// .ico에 담을 크기. Windows가 화면 배율·보기 방식에 맞는 것을 골라 쓴다.
const ICON_SIZES: [u32; 7] = [16, 24, 32, 48, 64, 128, 256];

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/brand.rs");
    println!("cargo:rerun-if-changed=ui/brand/fit-mark.path");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    embed_windows_icon();
}

#[cfg(windows)]
fn embed_windows_icon() {
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("cargo가 OUT_DIR를 준다"));
    let ico_path = out_dir.join("fit.ico");
    if let Err(e) = std::fs::write(&ico_path, ico_bytes(&ICON_SIZES)) {
        println!("cargo:warning=실행 파일 아이콘(.ico)을 만들지 못했습니다: {e}");
        return;
    }
    let mut resource = winresource::WindowsResource::new();
    resource
        .set_icon(&ico_path.to_string_lossy())
        // 리소스 컴파일러가 한글 인코딩을 잘못 읽을 수 있어 영문으로 적는다.
        .set("FileDescription", "FIT Control Room")
        .set("ProductName", "FIT");
    if let Err(e) = resource.compile() {
        println!("cargo:warning=실행 파일 아이콘을 넣지 못했습니다 (기본 아이콘으로 빌드): {e}");
    }
}

#[cfg(not(windows))]
fn embed_windows_icon() {
    println!(
        "cargo:warning=Windows가 아닌 곳에서 Windows용으로 빌드하면 실행 파일 아이콘은 넣지 않습니다."
    );
}

/// 여러 크기의 마크를 담은 .ico 파일 내용. 각 크기는 32비트 BMP(투명도 포함)로 넣는다.
fn ico_bytes(sizes: &[u32]) -> Vec<u8> {
    let images: Vec<Vec<u8>> = sizes
        .iter()
        .map(|&size| dib(size, &brand::mark_rgba(size)))
        .collect();
    let mut out = Vec::new();
    // ICONDIR: 예약(0), 종류(1 = 아이콘), 이미지 수
    out.extend(0u16.to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend((sizes.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * sizes.len() as u32;
    for (&size, image) in sizes.iter().zip(&images) {
        // ICONDIRENTRY: 너비·높이(256은 0으로 적는다), 색 수, 예약, 면 수, 비트 수, 크기, 위치
        let dim = if size >= 256 { 0 } else { size as u8 };
        out.extend([dim, dim, 0, 0]);
        out.extend(1u16.to_le_bytes());
        out.extend(32u16.to_le_bytes());
        out.extend((image.len() as u32).to_le_bytes());
        out.extend(offset.to_le_bytes());
        offset += image.len() as u32;
    }
    for image in images {
        out.extend(image);
    }
    out
}

/// 아이콘 한 장: BITMAPINFOHEADER + 아래에서 위로 쌓은 BGRA 픽셀 + AND 마스크(투명도는 알파로 처리하므로 모두 0).
fn dib(size: u32, rgba: &[u8]) -> Vec<u8> {
    let mask_row = size.div_ceil(32) * 4;
    let pixel_bytes = size * size * 4 + mask_row * size;
    let mut dib = Vec::with_capacity(40 + pixel_bytes as usize);
    dib.extend(40u32.to_le_bytes());
    dib.extend((size as i32).to_le_bytes());
    dib.extend((size as i32 * 2).to_le_bytes()); // 아이콘은 색 + 마스크라 높이를 두 배로 적는다
    dib.extend(1u16.to_le_bytes());
    dib.extend(32u16.to_le_bytes());
    dib.extend(0u32.to_le_bytes()); // BI_RGB (압축 없음)
    dib.extend(pixel_bytes.to_le_bytes());
    dib.extend([0u8; 16]); // 해상도·색표 (쓰지 않음)
    for y in (0..size).rev() {
        for x in 0..size {
            let i = ((y * size + x) * 4) as usize;
            dib.extend([rgba[i + 2], rgba[i + 1], rgba[i], rgba[i + 3]]);
        }
    }
    dib.extend(std::iter::repeat_n(0u8, (mask_row * size) as usize));
    dib
}
