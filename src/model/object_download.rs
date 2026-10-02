//! An object a viewer tab is still downloading, apart from its image series —
//! an RT Dose or RT Structure Set. Over a slow link these arrive minutes after
//! the images, and without a line of their own the tab would look finished.

/// Progress of one object download, as last reported by its worker.
#[derive(Debug, Clone, PartialEq)]
pub struct ObjectDownload {
    /// What is arriving, e.g. "RT Dose".
    pub label: String,
    /// Bytes received so far; 0 before the first byte, and for backends that
    /// cannot report their transfer.
    pub bytes: u64,
    /// Announced size; 0 when the server did not announce one.
    pub expected: u64,
    /// Average rate since the download started, bytes per second.
    pub bytes_per_sec: f64,
}

impl ObjectDownload {
    /// How far along, 0..=1, when the size is known.
    pub fn fraction(&self) -> Option<f32> {
        (self.expected > 0).then(|| (self.bytes as f64 / self.expected as f64).min(1.0) as f32)
    }

    /// `RT Dose… 60.4 / 157.8 MB at 0.40 MB/s`, dropping what is not known yet.
    pub fn text(&self) -> String {
        let mb = |b: u64| b as f64 / 1e6;
        let mut text = format!("Retrieving {}…", self.label);
        if self.bytes > 0 {
            if self.expected > 0 {
                text.push_str(&format!(
                    " {:.1} / {:.1} MB",
                    mb(self.bytes),
                    mb(self.expected)
                ));
            } else {
                text.push_str(&format!(" {:.1} MB", mb(self.bytes)));
            }
            text.push_str(&format!(" at {:.2} MB/s", self.bytes_per_sec / 1e6));
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dl(bytes: u64, expected: u64) -> ObjectDownload {
        ObjectDownload {
            label: "RT Dose".to_owned(),
            bytes,
            expected,
            bytes_per_sec: 400_000.0,
        }
    }

    #[test]
    fn text_shows_only_what_is_known() {
        assert_eq!(dl(0, 0).text(), "Retrieving RT Dose…");
        assert_eq!(
            dl(60_400_000, 0).text(),
            "Retrieving RT Dose… 60.4 MB at 0.40 MB/s"
        );
        assert_eq!(
            dl(60_400_000, 157_800_000).text(),
            "Retrieving RT Dose… 60.4 / 157.8 MB at 0.40 MB/s"
        );
    }

    #[test]
    fn fraction_needs_a_size() {
        assert_eq!(dl(5, 0).fraction(), None);
        assert_eq!(dl(5, 10).fraction(), Some(0.5));
        assert_eq!(dl(20, 10).fraction(), Some(1.0));
    }
}
