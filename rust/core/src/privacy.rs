// SPDX-License-Identifier: GPL-3.0-or-later
//! Privacy rules: what is stripped from photos, and where other apps may make OmniCam write.

/// EXIF tags removed from every JPEG ("Strip private metadata", on by default). GPS stays only
/// when the user turned geotagging on.
pub fn scrub_tags(keep_gps: bool) -> Vec<&'static str> {
    let gps = [
        "GPSLatitude",
        "GPSLatitudeRef",
        "GPSLongitude",
        "GPSLongitudeRef",
        "GPSAltitude",
        "GPSAltitudeRef",
        "GPSTimeStamp",
        "GPSDateStamp",
        "GPSProcessingMethod",
    ];
    let device = [
        "Make",
        "Model",
        "Software",
        "Artist",
        "Copyright",
        "ImageUniqueID",
        "CameraOwnerName",
        "BodySerialNumber",
        "LensMake",
        "LensModel",
        "LensSerialNumber",
        "UserComment",
        "MakerNote",
    ];
    let mut out: Vec<&'static str> = Vec::new();
    if !keep_gps {
        out.extend_from_slice(&gps);
    }
    out.extend_from_slice(&device);
    out
}

/// Facts about a caller's EXTRA_OUTPUT uri, gathered by the Android side.
#[derive(Debug, Default, serde::Deserialize)]
pub struct OutputFacts {
    pub scheme: Option<String>,
    pub authority: Option<String>,
    #[serde(default)]
    pub has_user_info: bool,
    #[serde(default = "minus_one")]
    pub port: i32,
    /// Package serving the authority (None if unknown).
    pub provider_package: Option<String>,
    /// MediaStore owner of the row (only for the "media" authority; None if it could not be read).
    pub media_owner: Option<String>,
    pub own_package: String,
}

fn minus_one() -> i32 {
    -1
}

/// Whether OmniCam may write a result to another app's EXTRA_OUTPUT: never to OmniCam's own photos
/// or files, and refuse when that cannot be checked. Rules follow GrapheneOS Camera's
/// ForeignOutputUri (MIT).
pub fn output_allowed(f: &OutputFacts) -> bool {
    if f.scheme.as_deref() != Some("content") {
        return false;
    }
    let Some(auth) = f.authority.as_deref() else {
        return false;
    };
    if f.has_user_info || f.port != -1 {
        return false; // "0@media" also reaches MediaStore
    }
    if f.provider_package.as_deref() == Some(f.own_package.as_str()) {
        return false;
    }
    if auth != "media" {
        return true;
    }
    matches!(f.media_owner.as_deref(), Some(o) if o != f.own_package)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(scheme: &str, auth: &str) -> OutputFacts {
        OutputFacts {
            scheme: Some(scheme.into()),
            authority: Some(auth.into()),
            port: -1,
            own_package: "app.omnicam".into(),
            ..Default::default()
        }
    }

    #[test]
    fn tags() {
        assert!(scrub_tags(false).contains(&"GPSLatitude"));
        assert!(!scrub_tags(true).contains(&"GPSLatitude"));
        assert!(scrub_tags(true).contains(&"Model"));
    }

    #[test]
    fn outputs() {
        assert!(!output_allowed(&facts("file", "x")));
        let mut f = facts("content", "com.whatsapp.provider");
        f.provider_package = Some("com.whatsapp".into());
        assert!(output_allowed(&f));
        f.provider_package = Some("app.omnicam".into());
        assert!(!output_allowed(&f));
        let mut m = facts("content", "media");
        assert!(!output_allowed(&m)); // owner unknown: refuse
        m.media_owner = Some("app.omnicam".into());
        assert!(!output_allowed(&m));
        m.media_owner = Some("com.whatsapp".into());
        assert!(output_allowed(&m));
        m.has_user_info = true;
        assert!(!output_allowed(&m));
    }
}
