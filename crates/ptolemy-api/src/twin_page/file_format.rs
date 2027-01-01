// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde::{Deserialize, Serialize};

pub const FORMAT_BYTES: usize = 1024;
const BYTE_ORDER_MARK: &[u8] = b"\xef\xbb\xbf";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FileFormat {
    Geojson,
    Csv,
    Pdf,
}

impl FileFormat {
    pub fn of(file: &[u8]) -> Option<Self> {
        let start = &file[..file.len().min(FORMAT_BYTES)];
        if start.starts_with(b"%PDF-") {
            return Some(Self::Pdf);
        }
        let is_binary = start
            .iter()
            .any(|byte| byte.is_ascii_control() && !byte.is_ascii_whitespace());
        if is_binary {
            return None;
        }
        let text = start.strip_prefix(BYTE_ORDER_MARK).unwrap_or(start);
        match text.trim_ascii_start().first()? {
            b'{' => Some(Self::Geojson),
            b'<' => None,
            _ => Some(Self::Csv),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Geojson => "GeoJSON",
            Self::Csv => "CSV",
            Self::Pdf => "PDF",
        }
    }

    pub fn content_type(self) -> &'static str {
        match self {
            Self::Geojson => "application/geo+json",
            Self::Csv => "text/csv",
            Self::Pdf => "application/pdf",
        }
    }

    pub fn download_as(self, uploaded_name: &str) -> String {
        let stem = uploaded_name
            .rsplit_once('.')
            .map_or(uploaded_name, |(stem, _)| stem);
        let extension = self.label().to_lowercase();
        format!(
            "attachment; filename*=UTF-8''{}.{extension}",
            utf8_percent_encode(stem, NON_ALPHANUMERIC)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_format_is_read_from_the_first_bytes() {
        let long_text = [b"name,lon,lat\n".as_slice(), &[b'a'; FORMAT_BYTES], b"\0"].concat();
        let cases: [(&[u8], Option<FileFormat>); 14] = [
            (b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\0", Some(FileFormat::Pdf)),
            (
                b"{\"type\": \"FeatureCollection\"}",
                Some(FileFormat::Geojson),
            ),
            (b"\xef\xbb\xbf\r\n {}", Some(FileFormat::Geojson)),
            (
                b"name,lon,lat\r\n\"Queen\tSt\",-79,43\n",
                Some(FileFormat::Csv),
            ),
            (b"Stra\xdfe;lon;lat\n", Some(FileFormat::Csv)),
            (&long_text, Some(FileFormat::Csv)),
            (b"<html><script>alert(1)</script></html>", None),
            (b"\xef\xbb\xbf \n<!doctype html>", None),
            (b"<?xml version=\"1.0\"?><svg onload=\"alert(1)\"/>", None),
            (b"\x89PNG\r\n\x1a\n", None),
            (b"PK\x03\x04", None),
            (b"n\0a\0m\0e\0", None),
            (b"", None),
            (b" \n", None),
        ];
        for (file, format) in cases {
            assert_eq!(FileFormat::of(file), format, "{}", file.escape_ascii());
        }
    }

    #[test]
    fn a_download_has_the_extension_of_its_format_and_a_safe_name() {
        assert_eq!(
            FileFormat::Pdf.download_as("plan.html"),
            "attachment; filename*=UTF-8''plan.pdf"
        );
        assert_eq!(
            FileFormat::Csv.download_as("B\u{e4}ume\r\n\"x\""),
            "attachment; filename*=UTF-8''B%C3%A4ume%0D%0A%22x%22.csv"
        );
    }
}
