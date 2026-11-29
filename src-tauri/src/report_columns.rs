//! # Module `report_columns`
//!
//! The metadata columns of the CSV, PDF and HTML reports, in one table shared
//! by the three writers: order, group (file / picture / sound), labels, PDF
//! width, the setting that enables each one and the `FileMeta` field it shows.
//!
//! The status and checksum columns are not listed: they depend on the job's
//! hash algorithm, not on `FileMeta`. `col_md5` enables the checksum column.

use crate::metadata::FileMeta;
use crate::settings::Settings;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group { File, Picture, Sound }

impl Group {
    /// Title of the group in the report header. The file columns come first
    /// and need none.
    pub fn title(self) -> &'static str {
        match self {
            Group::File    => "",
            Group::Picture => "Picture",
            Group::Sound   => "Sound",
        }
    }
}

impl Group {
    /// Title of the group's column in portrait reports, where the file
    /// columns have one too.
    pub fn name(self) -> &'static str {
        match self {
            Group::File    => "File",
            Group::Picture => "Picture",
            Group::Sound   => "Sound",
        }
    }
}

pub struct Column {
    pub group:     Group,
    /// Header in the PDF and HTML reports, under the group title.
    pub label:     &'static str,
    /// Header in the CSV, which has no group row: never ambiguous.
    pub csv_label: &'static str,
    /// Widest the column gets in the PDF (mm).
    pub width:     f32,
    enabled:       fn(&Settings) -> bool,
    pub value:     fn(&FileMeta) -> &str,
}

/// `(group, label, csv label, width, setting, field)` → `Column`.
macro_rules! col {
    ($group:ident, $label:expr, $csv:expr, $width:expr, $set:ident, $field:ident) => {
        Column {
            group: Group::$group, label: $label, csv_label: $csv, width: $width,
            enabled: |s| s.$set, value: |m| &m.$field,
        }
    };
}

/// Every column, in report order. Columns of a group must stay together.
pub const COLUMNS: &[Column] = &[
    col!(File,    "Name",        "Name",               40.0, col_name,           name),
    col!(File,    "Type",        "Type",               13.0, col_type,           file_type),
    col!(File,    "Size",        "Size",               18.0, col_size,           size_human),
    col!(File,    "Duration",    "Duration",           15.0, col_duration,       duration),
    col!(Picture, "Resolution",  "Resolution",         20.0, col_resolution,     resolution),
    col!(Picture, "Codec",       "Codec",              24.0, col_codec,          codec),
    col!(Picture, "Bit Depth",   "Bit Depth",          14.0, col_bit_depth,      bit_depth),
    col!(Picture, "Chroma",      "Chroma Subsampling", 15.0, col_chroma,         chroma),
    col!(Picture, "Gamut",       "Gamut",              24.0, col_color_space,    color_space),
    col!(Picture, "Gamma/Log",   "Gamma / Log",        20.0, col_transfer,       transfer),
    col!(Picture, "Camera",      "Camera",             30.0, col_camera,         camera),
    col!(Picture, "ISO",         "ISO",                10.0, col_iso,            iso),
    col!(Picture, "WB",          "White Balance",      11.0, col_white_balance,  white_balance),
    col!(Sound,   "Codec",       "Audio Codec",        18.0, col_audio_codec,    audio_codec),
    col!(Sound,   "Bit Depth",   "Audio Bit Depth",    14.0, col_audio_bit_depth, audio_bit_depth),
    col!(Sound,   "Sample Rate", "Sample Rate",        17.0, col_sample_rate,    sample_rate),
    col!(Sound,   "Channels",    "Audio Channels",     24.0, col_audio_channels, audio_channels),
];

/// Columns enabled in the settings (CSV: a stable set, whatever the files hold).
pub fn enabled(s: &Settings) -> Vec<&'static Column> {
    COLUMNS.iter().filter(|c| (c.enabled)(s)).collect()
}

/// Enabled columns holding at least one value (PDF, HTML): a card without
/// sound has no Sound columns taking the place of the others.
pub fn used<'a>(
    s: &Settings, metas: impl Iterator<Item = &'a FileMeta> + Clone,
) -> Vec<&'static Column> {
    enabled(s).into_iter()
        .filter(|c| metas.clone().any(|m| !(c.value)(m).is_empty()))
        .collect()
}

/// Label of the checksum column, empty when there is no hash or when the
/// column is disabled.
pub fn hash_label<'a>(s: &Settings, hash_col: &'a str) -> &'a str {
    if s.col_md5 { hash_col } else { "" }
}

/// Consecutive columns of the same group: `(group, number of columns)`.
pub fn group_spans(cols: &[&Column]) -> Vec<(Group, usize)> {
    let mut spans: Vec<(Group, usize)> = Vec::new();
    for c in cols {
        match spans.last_mut() {
            Some((g, n)) if *g == c.group => *n += 1,
            _ => spans.push((c.group, 1)),
        }
    }
    spans
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_are_contiguous_and_csv_labels_unique() {
        let all: Vec<&Column> = COLUMNS.iter().collect();
        assert_eq!(group_spans(&all), [(Group::File, 4), (Group::Picture, 9), (Group::Sound, 4)]);
        let mut labels: Vec<_> = COLUMNS.iter().map(|c| c.csv_label).collect();
        labels.sort();
        labels.dedup();
        assert_eq!(labels.len(), COLUMNS.len());
    }

    #[test]
    fn columns_empty_in_the_whole_report_are_left_out() {
        let s = Settings::default();
        let clip = FileMeta { name: "a.mov".into(), codec: "ProRes".into(), ..Default::default() };
        let wav  = FileMeta { name: "a.wav".into(), audio_codec: "PCM".into(), ..Default::default() };
        let labels = |m: &[FileMeta], s: &Settings| used(s, m.iter()).iter()
            .map(|c| c.csv_label).collect::<Vec<_>>();
        assert_eq!(labels(&[clip.clone()], &s), ["Name", "Codec"]);
        assert_eq!(labels(&[clip.clone(), wav.clone()], &s), ["Name", "Codec", "Audio Codec"]);
        let no_sound = Settings { col_audio_codec: false, ..Settings::default() };
        assert_eq!(labels(&[clip, wav], &no_sound), ["Name", "Codec"]);
        assert_eq!(enabled(&s).len(), COLUMNS.len());
    }

    #[test]
    fn checksum_column_follows_its_setting() {
        let off = Settings { col_md5: false, ..Settings::default() };
        assert_eq!(hash_label(&Settings::default(), "MD5"), "MD5");
        assert_eq!(hash_label(&off, "MD5"), "");
    }
}
