//! 图片必须在登记资源前成功解码。响应头和上游声明的宽高都不是文件有效性的证据。
use image::{ImageDecoder, ImageFormat, ImageReader, Limits};
use std::{
    io::{BufRead, Seek},
    path::Path,
};

fn verify<R: BufRead + Seek>(mut reader: ImageReader<R>) -> Option<(String, u32, u32)> {
    let format = reader.format()?;
    if !matches!(
        format,
        ImageFormat::Png
            | ImageFormat::Jpeg
            | ImageFormat::WebP
            | ImageFormat::Gif
            | ImageFormat::Bmp
    ) {
        return None;
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(32768);
    limits.max_image_height = Some(32768);
    limits.max_alloc = Some(256 << 20);
    reader.limits(limits);
    let decoder = reader.into_decoder().ok()?;
    let (w, h) = decoder.dimensions();
    if w == 0
        || h == 0
        || u64::from(w) * u64::from(h) > 64 << 20
        || decoder.total_bytes() > 256 << 20
    {
        return None;
    }
    image::DynamicImage::from_decoder(decoder).ok()?;
    Some((format.to_mime_type().into(), w, h))
}

pub(super) async fn file(path: &Path) -> Option<(String, u32, u32)> {
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || {
        verify(ImageReader::open(path).ok()?.with_guessed_format().ok()?)
    })
    .await
    .ok()?
}

#[cfg(test)]
use std::io::Cursor;
#[cfg(test)]
async fn decode(bytes: Vec<u8>) -> Option<(Vec<u8>, String, u32, u32)> {
    let (mime, w, h) = verify(
        ImageReader::new(Cursor::new(&bytes))
            .with_guessed_format()
            .ok()?,
    )?;
    Some((bytes, mime, w, h))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn bounded_decoding_accepts_supported_images_but_not_truncated_or_oversized_files() {
        let frame = image::RgbImage::from_pixel(7, 3, image::Rgb([99, 80, 20]));
        for fmt in [
            ImageFormat::Png,
            ImageFormat::Jpeg,
            ImageFormat::WebP,
            ImageFormat::Gif,
            ImageFormat::Bmp,
        ] {
            let mut out = Cursor::new(vec![]);
            frame.write_to(&mut out, fmt).unwrap();
            let (_, mime, width, height) = decode(out.into_inner()).await.unwrap();
            assert_eq!((width, height), (7, 3));
            assert_eq!(mime, fmt.to_mime_type());
        }
        let mut out = Cursor::new(vec![]);
        image::GrayImage::new(32769, 1)
            .write_to(&mut out, ImageFormat::Png)
            .unwrap();
        assert!(decode(out.into_inner()).await.is_none());
        let mut out = Cursor::new(vec![]);
        frame.write_to(&mut out, ImageFormat::Png).unwrap();
        assert!(decode(out.into_inner()[..33].to_vec()).await.is_none());
    }
}
