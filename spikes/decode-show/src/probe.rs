//! Reading the few stream facts the spike needs: time base, size, frame rates and the
//! display rotation of portrait phone video.

use ffmpeg_next as ffmpeg;
use ffmpeg_next::ffi as ff;

/// What has to be done to a decoded picture to show it upright.
/// Named after the turn we apply, not after the metadata value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rotation {
    None,
    /// Turn 90 degrees clockwise (ffmpeg CLI: `transpose=clock`).
    Cw90,
    /// Turn 180 degrees.
    R180,
    /// Turn 90 degrees counter-clockwise (ffmpeg CLI: `transpose=cclock`).
    Ccw90,
}

impl Rotation {
    /// True when width and height swap.
    pub fn swaps_axes(self) -> bool {
        matches!(self, Rotation::Cw90 | Rotation::Ccw90)
    }
}

pub struct StreamInfo {
    pub index: usize,
    pub codec: String,
    /// Time base as (numerator, denominator): one PTS unit is num/den seconds.
    pub time_base: (i32, i32),
    pub width: u32,
    pub height: u32,
    pub avg_frame_rate: (i32, i32),
    pub r_frame_rate: (i32, i32),
    /// The raw angle stored in the display matrix, as ffprobe prints it ("rotation=90").
    pub matrix_rotation_deg: Option<f64>,
    pub mirrored: bool,
    pub rotation: Rotation,
}

pub fn probe(path: &str) -> Result<StreamInfo, ffmpeg::Error> {
    let input = ffmpeg::format::input(&path)?;
    let st = input
        .streams()
        .best(ffmpeg::media::Type::Video)
        .ok_or(ffmpeg::Error::StreamNotFound)?;
    let tb = st.time_base();
    let params = st.parameters();
    // SAFETY: `params` points to the stream's AVCodecParameters, valid while `input` lives.
    let (codec_id, width, height) = unsafe {
        let p = params.as_ptr();
        ((*p).codec_id, (*p).width as u32, (*p).height as u32)
    };
    let (matrix_rotation_deg, mirrored, rotation) = unsafe { display_rotation(st.as_ptr()) };
    let avg = st.avg_frame_rate();
    let r = st.rate();
    Ok(StreamInfo {
        index: st.index(),
        codec: ffmpeg::codec::Id::from(codec_id).name().to_string(),
        time_base: (tb.numerator(), tb.denominator()),
        width,
        height,
        avg_frame_rate: (avg.numerator(), avg.denominator()),
        r_frame_rate: (r.numerator(), r.denominator()),
        matrix_rotation_deg,
        mirrored,
        rotation,
    })
}

/// Reads the display matrix ("rotation" side data) of a stream.
///
/// Same rule as the ffmpeg command-line tool's autorotate (fftools `get_rotation`):
/// `av_display_rotation_get` returns the counter-clockwise angle stored in the matrix;
/// the clockwise turn needed to show the picture upright is the negative of that.
/// The owner's phone stores 90 (ffprobe prints "rotation=90"), which means: turn 90 degrees
/// counter-clockwise. Verified against `ffmpeg` autorotate with a known test pattern.
///
/// SAFETY: `st` must be a valid AVStream pointer.
unsafe fn display_rotation(st: *const ff::AVStream) -> (Option<f64>, bool, Rotation) {
    unsafe {
        let par = (*st).codecpar;
        let sd = ff::av_packet_side_data_get(
            (*par).coded_side_data,
            (*par).nb_coded_side_data,
            ff::AVPacketSideDataType::AV_PKT_DATA_DISPLAYMATRIX,
        );
        if sd.is_null() || (*sd).size < 9 * 4 {
            return (None, false, Rotation::None);
        }
        let m = (*sd).data as *const i32;
        let ccw = ff::av_display_rotation_get(m);
        // A negative determinant of the 2x2 part means the matrix also mirrors the picture.
        let mm = std::slice::from_raw_parts(m, 9);
        let mirrored = (mm[0] as i64 * mm[4] as i64 - mm[1] as i64 * mm[3] as i64) < 0;
        // Clockwise turn in [0, 360), rounded to whole degrees like ffmpeg does.
        let cw = (-ccw.round()).rem_euclid(360.0);
        let rotation = match cw as i64 {
            90 => Rotation::Cw90,
            180 => Rotation::R180,
            270 => Rotation::Ccw90,
            _ => Rotation::None,
        };
        (Some(ccw), mirrored, rotation)
    }
}
