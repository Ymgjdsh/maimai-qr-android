//! Ordinary image variants from wechat-core's MIT-licensed media_discovery.rs.
//! Copyright (c) 2026 Nick Yu and contributors.
use anyhow::{Context, Result, ensure};
use wechat_protocol::{
    media::{AsyncDownloadSink, CdnClient, MediaDescriptor, MediaQuality, TpMediaDescriptor},
    transport::{Clock, HttpTransport, TransportFuture},
};

pub const MAX_BYTES: usize = 8 * 1024 * 1024;
const MAX_PIXELS: u64 = 12_000_000;

#[derive(Clone)]
pub enum ImagePlan {
    Cdn(MediaDescriptor),
    Tp(TpMediaDescriptor),
}

type Fields = (
    MediaQuality,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
);
const VARIANTS: [Fields; 3] = [
    (
        MediaQuality::Original,
        "cdnbigimgurl",
        "aeskey",
        "hdlength",
        "tphdurl",
        "aeskey",
        "tphdlength",
    ),
    (
        MediaQuality::Standard,
        "cdnmidimgurl",
        "aeskey",
        "length",
        "tpurl",
        "aeskey",
        "tplength",
    ),
    (
        MediaQuality::Thumbnail,
        "cdnthumburl",
        "cdnthumbaeskey",
        "cdnthumblength",
        "tpthumburl",
        "tpthumbaeskey",
        "tpthumblength",
    ),
];

pub fn discover(content: &str) -> Result<Vec<ImagePlan>> {
    let xml = content.trim_start();
    ensure!(xml.len() <= 1024 * 1024, "media_metadata_limit");
    let upper = xml.to_ascii_uppercase();
    ensure!(
        !upper.contains("<!DOCTYPE") && !upper.contains("<!ENTITY"),
        "media_metadata_invalid"
    );
    let doc = roxmltree::Document::parse(xml)?;
    let mut targets = doc
        .descendants()
        .filter(|n| n.has_tag_name("img") && n.tag_name().namespace().is_none());
    let img = targets.next().context("media_metadata_invalid")?;
    ensure!(targets.next().is_none(), "media_metadata_invalid");
    let expiry = number(img.attribute("expiretime")).or_else(|| number(img.attribute("expire")));
    let mut plans = Vec::new();
    for (quality, cdn_url, cdn_aes, cdn_size, tp_url, tp_aes, tp_size) in VARIANTS {
        let original = quality == MediaQuality::Original;
        let md5 = original
            .then(|| attribute(img, "md5"))
            .flatten()
            .map(str::to_owned);
        if let Some(file_id) = attribute(img, cdn_url) {
            let bytes = number(img.attribute(cdn_size));
            if bytes != Some(0) {
                plans.push(ImagePlan::Cdn(MediaDescriptor {
                    file_id: file_id.into(),
                    aes_key: key(img.attribute(cdn_aes))?,
                    quality,
                    expected_bytes: bytes,
                    expected_md5: md5,
                    strict_size: false,
                    expires_at: expiry,
                }));
            }
        } else if let Some(url) = attribute(img, tp_url) {
            let bytes = number(img.attribute(tp_size));
            if bytes == Some(0) {
                continue;
            }
            wechat_protocol::media::validate_tp_media_url(url)?;
            let auth_key = attribute(img, "tpauthkey").context("media_metadata_invalid")?;
            wechat_protocol::media::validate_tp_auth_key(auth_key)?;
            if let Some(md5) = &md5 {
                ensure!(
                    md5.len() == 32 && md5.bytes().all(|b| b.is_ascii_hexdigit()),
                    "media_metadata_invalid"
                );
            }
            let aes = attribute(img, tp_aes).or_else(|| {
                (tp_aes == "tpthumbaeskey")
                    .then(|| attribute(img, "aeskey"))
                    .flatten()
            });
            plans.push(ImagePlan::Tp(TpMediaDescriptor {
                url: url.into(),
                auth_key: auth_key.into(),
                aes_key: key(aes)?,
                quality,
                expected_bytes: bytes,
                expected_md5: md5,
                strict_size: original,
                expires_at: expiry,
            }));
        }
    }
    ensure!(!plans.is_empty(), "media_missing");
    Ok(plans)
}

fn number(value: Option<&str>) -> Option<u64> {
    value
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|s| s.parse().ok())
}

fn attribute<'a, 'i>(node: roxmltree::Node<'a, 'i>, name: &str) -> Option<&'a str> {
    node.attribute(name).filter(|s| !s.is_empty())
}

fn key(value: Option<&str>) -> Result<Vec<u8>> {
    let value = value.context("media_key_missing")?;
    ensure!(value.len() == 32, "media_metadata_invalid");
    Ok(hex::decode(value)?)
}

#[derive(Default)]
struct ImageSink(Vec<u8>);

impl AsyncDownloadSink for ImageSink {
    fn write_all<'a>(&'a mut self, buf: &'a [u8]) -> TransportFuture<'a, Result<()>> {
        Box::pin(async move {
            ensure!(
                buf.len() <= MAX_BYTES.saturating_sub(self.0.len()),
                "image_size_limit"
            );
            self.0.extend_from_slice(buf);
            Ok(())
        })
    }
}

pub async fn download(
    plan: &ImagePlan,
    cdn: Option<&CdnClient>,
    http: &dyn HttpTransport,
    clock: &dyn Clock,
) -> Result<(String, Vec<u8>)> {
    let mut sink = ImageSink::default();
    match plan {
        ImagePlan::Cdn(descriptor) => {
            cdn.context("cdn_unavailable")?
                .download_to_with_progress_async(descriptor, http, clock, |_, _| Ok(()), &mut sink)
                .await?;
        }
        ImagePlan::Tp(descriptor) => {
            wechat_protocol::media::fetch_tp_media_to_async(
                descriptor,
                http,
                clock,
                |_, _| Ok(()),
                &mut sink,
            )
            .await?;
        }
    }
    let content_type = validate_image(&sink.0)?;
    Ok((content_type, sink.0))
}

fn validate_image(bytes: &[u8]) -> Result<String> {
    ensure!(bytes.len() <= MAX_BYTES, "image_size_limit");
    let info = wechat_media::inspect_image(bytes)?;
    ensure!(
        matches!(
            info.content_type.as_str(),
            "image/png" | "image/jpeg" | "image/webp" | "image/gif" | "image/bmp"
        ),
        "image_format_unsupported"
    );
    ensure!(
        u64::from(info.width) * u64::from(info.height) <= MAX_PIXELS,
        "image_pixel_limit"
    );
    Ok(info.content_type)
}

pub fn validate_fixture(bytes: &[u8]) -> Result<String> {
    validate_image(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wechat_protocol::{
        crypto,
        transport::{HttpRequest, HttpResponse},
    };

    const PNG: &str = "89504e470d0a1a0a0000000d4948445200000001000000010804000000b51c0c020000000b4944415478da6364f80f00010501012718e3660000000049454e44ae426082";

    struct TestClock;

    impl Clock for TestClock {
        fn monotonic_ms(&self) -> u64 {
            0
        }
        fn unix_time_ms(&self) -> Result<u64> {
            Ok(100_000)
        }
    }

    struct FixtureHttp(Vec<u8>);

    impl HttpTransport for FixtureHttp {
        fn send<'a>(&'a self, request: HttpRequest) -> TransportFuture<'a, Result<HttpResponse>> {
            Box::pin(async move {
                ensure!(
                    self.0.len() <= request.max_response_bytes,
                    "oversize_fixture"
                );
                Ok(HttpResponse {
                    status: 200,
                    headers: vec![("Content-Length".into(), self.0.len().to_string())],
                    body: self.0.clone(),
                })
            })
        }
    }

    #[tokio::test]
    async fn synthetic_download_validates_plaintext_before_returning_image() {
        let png = hex::decode(PNG).unwrap();
        let key = [1; 16];
        // Synthetic PNG encrypted independently with JDK AES/ECB/PKCS5Padding.
        let http = FixtureHttp(
            hex::decode(concat!(
                "f68080b472d9245aa6bf94a746c5ced4973cce281b9ae1b8051efdc114660e90a3",
                "59296a811dc4cdc5495b34f054f86255fb8bb73ef8785e7a7ae0e4c0d01d75018",
                "7d1dc949ed25a6632533413b71a72",
            ))
            .unwrap(),
        );
        // The URL shape comes from the upstream TP fixture. FixtureHttp cannot contact it.
        let mut descriptor = TpMediaDescriptor {
            url: "https://wwfile.work.weixin.qq.com/cgi-bin/download?f=synthetic".into(),
            auth_key: "synthetic".into(),
            aes_key: key.to_vec(),
            quality: MediaQuality::Original,
            expected_bytes: Some(png.len() as u64),
            expected_md5: Some(hex::encode(crypto::md5(&png))),
            strict_size: true,
            expires_at: Some(120),
        };
        let actual = download(&ImagePlan::Tp(descriptor.clone()), None, &http, &TestClock)
            .await
            .unwrap();
        assert_eq!(actual, ("image/png".to_owned(), png));
        descriptor.expected_md5 = Some("11111111111111111111111111111111".into());
        assert!(
            download(&ImagePlan::Tp(descriptor), None, &http, &TestClock)
                .await
                .is_err()
        );
    }

    #[test]
    fn chooses_original_then_standard_and_preserves_verification_fields() {
        let xml = r#"<msg><img cdnbigimgurl="original" cdnmidimgurl="standard" aeskey="01010101010101010101010101010101" hdlength="99" length="80" md5="11111111111111111111111111111111" expire="80"/></msg>"#;
        let plans = discover(xml).unwrap();
        let [ImagePlan::Cdn(a), ImagePlan::Cdn(b)] = plans.as_slice() else {
            panic!()
        };
        assert_eq!(a.quality, MediaQuality::Original);
        assert_eq!(a.expected_bytes, Some(99));
        assert_eq!(
            a.expected_md5.as_deref(),
            Some("11111111111111111111111111111111")
        );
        assert!(!a.strict_size);
        assert_eq!(b.quality, MediaQuality::Standard);
        assert_eq!(b.expires_at, Some(80));
        assert!(b.expected_md5.is_none());
        assert!(discover(&xml.replace("01010101010101010101010101010101", "broken")).is_err());
        assert!(discover("<msg><img/><img/></msg>").is_err());
    }

    #[tokio::test]
    async fn rejects_oversize_download_and_nonimage_bytes() {
        let mut sink = ImageSink::default();
        assert!(sink.write_all(&vec![0; MAX_BYTES + 1]).await.is_err());
        assert!(sink.0.is_empty());
        assert!(validate_image(b"<html>failed</html>").is_err());
        let png = hex::decode(PNG).unwrap();
        assert_eq!(validate_image(&png).unwrap(), "image/png");
    }
}
