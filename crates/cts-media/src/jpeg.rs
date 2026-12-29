//! Small pictures as JPEG, for the thumbnail cache. Uses FFmpeg's own encoder and decoder without a file format
//! around them: JPEG data is one packet.

use ffmpeg_next as ffmpeg;
use ffmpeg_next::codec::{Context, Id};
use ffmpeg_next::format::Pixel;

use crate::MediaError;
use crate::vaapi::Scaler;

/// FFmpeg's quality scale: 1 is best, 31 worst. 4 shows no blocks at thumbnail size.
const QUALITY: i32 = 4;

/// Packs tightly packed RGBA pixels. Alpha is dropped, because JPEG has none.
///
/// Panics if `rgba` doesn't hold exactly `width` × `height` pixels.
pub fn encode((width, height): (u32, u32), rgba: &[u8]) -> Result<Vec<u8>, MediaError> {
    let row = width as usize * 4;
    assert_eq!(rgba.len(), row * height as usize, "the size of the picture");
    let mut picture = ffmpeg::frame::Video::new(Pixel::RGBA, width, height);
    let stride = picture.stride(0);
    let rows_out = picture.data_mut(0).chunks_mut(stride);
    for (out, pixels) in rows_out.zip(rgba.chunks_exact(row)) {
        out[..row].copy_from_slice(pixels);
    }
    encode_frame(&picture).map_err(jpeg_error)
}

fn encode_frame(picture: &ffmpeg::frame::Video) -> Result<Vec<u8>, ffmpeg::Error> {
    let (width, height) = (picture.width(), picture.height());
    let mut converted = ffmpeg::frame::Video::empty();
    Scaler::new(
        (Pixel::RGBA, width, height),
        (Pixel::YUV420P, width, height),
    )?
    .run(picture, &mut converted)?;
    converted.set_pts(Some(0));

    let codec = ffmpeg::encoder::find(Id::MJPEG).ok_or(ffmpeg::Error::EncoderNotFound)?;
    let mut context = Context::new_with_codec(codec);
    // Limited range isn't standard JPEG. FFmpeg marks and reads it, and the full-range formats that JPEG normally
    // uses make swscale print a warning for every picture.
    context.compliance(ffmpeg::codec::Compliance::Unofficial);
    let mut encoder = context.encoder().video()?;
    encoder.set_width(width);
    encoder.set_height(height);
    encoder.set_format(Pixel::YUV420P);
    encoder.set_color_range(ffmpeg::color::Range::MPEG);
    encoder.set_time_base((1, 1));
    encoder.set_qmin(QUALITY);
    encoder.set_qmax(QUALITY);
    let mut encoder = encoder.open()?;
    encoder.send_frame(&converted)?;
    let mut packet = ffmpeg::Packet::empty();
    encoder.receive_packet(&mut packet)?;
    Ok(packet.data().unwrap_or_default().to_vec())
}

/// Width, height and tightly packed RGBA pixels of JPEG data written by [`encode`].
pub fn decode(jpeg: &[u8]) -> Result<((u32, u32), Vec<u8>), MediaError> {
    decode_frame(jpeg).map_err(jpeg_error)
}

fn decode_frame(jpeg: &[u8]) -> Result<((u32, u32), Vec<u8>), ffmpeg::Error> {
    let codec = ffmpeg::decoder::find(Id::MJPEG).ok_or(ffmpeg::Error::DecoderNotFound)?;
    let mut decoder = Context::new_with_codec(codec).decoder().video()?;
    decoder.send_packet(&ffmpeg::Packet::copy(jpeg))?;
    let mut decoded = ffmpeg::frame::Video::empty();
    decoder.receive_frame(&mut decoded)?;
    let (width, height) = (decoded.width(), decoded.height());
    let mut picture = ffmpeg::frame::Video::empty();
    Scaler::new(
        (decoded.format(), width, height),
        (Pixel::RGBA, width, height),
    )?
    .run(&decoded, &mut picture)?;
    let row = width as usize * 4;
    let rgba = picture
        .data(0)
        .chunks(picture.stride(0))
        .take(height as usize)
        .flat_map(|line| &line[..row])
        .copied()
        .collect();
    Ok(((width, height), rgba))
}

fn jpeg_error(err: ffmpeg::Error) -> MediaError {
    MediaError::Jpeg {
        message: err.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_and_places_survive() {
        // Four flat quarters; the width is no multiple of the usual row padding.
        let (width, height) = (102, 58);
        let quarters = [[200, 30, 30], [30, 180, 40], [20, 40, 210], [240, 240, 240]];
        let colour = |x: u32, y: u32| quarters[usize::from(x >= 51) + 2 * usize::from(y >= 29)];
        let mut rgba = Vec::new();
        for y in 0..height {
            for x in 0..width {
                let [r, g, b] = colour(x, y);
                rgba.extend([r, g, b, 255]);
            }
        }
        let jpeg = encode((width, height), &rgba).unwrap();
        assert!(jpeg.len() < rgba.len() / 8, "{} bytes", jpeg.len());
        let (size, back) = decode(&jpeg).unwrap();
        assert_eq!(size, (width, height));
        assert_eq!(back.len(), rgba.len());
        for (x, y) in [(10, 10), (90, 10), (10, 50), (90, 50)] {
            let at = ((y * width + x) * 4) as usize;
            let [r, g, b] = colour(x, y);
            for (got, wanted) in back[at..at + 4].iter().zip([r, g, b, 255]) {
                assert!(got.abs_diff(wanted) <= 4, "{x},{y}: {got} for {wanted}");
            }
        }
    }

    #[test]
    fn damaged_data_is_an_error() {
        assert!(decode(b"").is_err());
        assert!(decode(b"not a picture").is_err());
    }
}
