use super::*;
use axum::{body::Body, http::Request};
use base64::{Engine, engine::general_purpose::STANDARD};
use image::{ImageEncoder, Luma, Pixel};
use qrcode::{Color, EcLevel, QrCode};
use std::time::Duration;
use tokio::sync::Semaphore;

static RENDERS: Semaphore = Semaphore::const_new(24);

pub(super) fn validate(rail: &str, raw: &str) -> Result<()> {
    ensure(
        !raw.is_empty()
            && raw.len() <= 512
            && raw.bytes().all(|b| b.is_ascii_graphic() && b != b'\\'),
        "收款码内容无效",
    )?;
    let token = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    };
    let url = reqwest::Url::parse(raw).map_err(|_| bad("无法识别此通道的收款码"))?;
    let ok = match rail {
        "alipay" => {
            raw.starts_with("https://qr.alipay.com/")
                && url.host_str() == Some("qr.alipay.com")
                && url.path().strip_prefix('/').is_some_and(token)
        }
        "wechat" => {
            raw.strip_prefix("wxp://").is_some_and(token)
                || (url.scheme() == "weixin"
                    && url.host_str() == Some("wxpay")
                    && matches!(url.path(), "/bizpayurl" | "/bizpayurl/")
                    && url.query().is_some_and(|s| !s.is_empty()))
        }
        _ => false,
    };
    ensure(
        ok && url.username().is_empty()
            && url.password().is_none()
            && url.port().is_none()
            && url.fragment().is_none(),
        "请选择所选支付通道的收款码",
    )
}
fn render(raw: &str) -> Result<String> {
    let code = QrCode::with_error_correction_level(raw.as_bytes(), EcLevel::M)
        .map_err(|_| bad("收款码内容过长"))?;
    let n = code.width() as u32;
    let scale = 6;
    let image = image::GrayImage::from_fn((n + 8) * scale, (n + 8) * scale, |x, y| {
        let (i, j) = (x / scale, y / scale);
        Luma([
            if (4..n + 4).contains(&i)
                && (4..n + 4).contains(&j)
                && code[((i - 4) as usize, (j - 4) as usize)] == Color::Dark
            {
                0
            } else {
                255
            },
        ])
    });
    let mut png = vec![];
    image::codecs::png::PngEncoder::new(&mut png)
        .write_image(&image, image.width(), image.height(), image::ColorType::L8)
        .map_err(|_| unavailable("收款码暂不可显示"))?;
    Ok(STANDARD.encode(png))
}
fn extract(data: &[u8], rail: &str) -> Result<String> {
    let image = crate::c2c_evidence::decode(data)?;
    let small = if image.width().max(image.height()) > 1600 {
        image.thumbnail(1600, 1600)
    } else {
        image
    };
    let rgba = small.to_rgba8();
    let gray = image::GrayImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        let p = rgba.get_pixel(x, y);
        let a = u16::from(p[3]);
        Luma([((u16::from(p.to_luma()[0]) * a + 255 * (255 - a) + 127) / 255) as u8])
    });
    let mut decoder = quircs::Quirc::default();
    let mut codes = decoder
        .identify(gray.width() as usize, gray.height() as usize, &gray)
        .filter_map(|c| c.ok().and_then(|c| c.decode().ok()));
    let code = codes
        .next()
        .ok_or_else(|| bad("未识别到收款码，请选择清晰的原图"))?;
    ensure(codes.next().is_none(), "请选择只有一个收款码的图片")?;
    let contents = String::from_utf8(code.payload).map_err(|_| bad("收款码内容无效"))?;
    if rail == "wallet" {
        crate::wallet_pay::parse_code(&contents)?;
    } else {
        validate(rail, &contents)?;
    }
    Ok(contents)
}
pub async fn scan(
    State(a): State<App>,
    Path(channel): Path<String>,
    req: Request<Body>,
) -> Result<Json<Value>> {
    ensure(
        matches!(channel.as_str(), "wechat" | "alipay"),
        "请先选择支付宝或微信",
    )?;
    scan_for(a, channel, req).await
}
pub async fn scan_wallet(State(a): State<App>, req: Request<Body>) -> Result<Json<Value>> {
    scan_for(a, "wallet".into(), req).await
}
async fn scan_for(a: App, channel: String, req: Request<Body>) -> Result<Json<Value>> {
    let h = req.headers().clone();
    let u = {
        let mut c = a.db.acquire().await?;
        let u = auth::user(&mut c, &h).await?;
        u.active()?;
        ensure(u.role == "customer", "请使用顾客账户")?;
        u
    };
    auth::rate(&a, format!("payee-qr/{}", u.id), 40)?;
    let permit = crate::c2c_evidence::UPLOADS.try_acquire().map_err(|_| {
        Error(
            StatusCode::TOO_MANY_REQUESTS,
            "图片处理繁忙，请稍后重试".into(),
        )
    })?;
    let data = tokio::time::timeout(
        Duration::from_secs(20),
        crate::c2c_evidence::image_body(req),
    )
    .await
    .map_err(|_| bad("图片传输超时"))??;
    let rail = channel.clone();
    let (contents, base64) = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let s = extract(&data, &rail)?;
        let png = render(&s)?;
        Ok::<_, Error>((s, png))
    })
    .await
    .map_err(|_| unavailable("收款码识别暂不可用"))??;
    let mut c = a.db.acquire().await?;
    auth::user(&mut c, &h).await?.active()?;
    Ok(Json(
        json!({"owner":u.id,"id":digest(contents.as_bytes()),"channel":channel,"qr":contents,"mime":"image/png","base64":base64}),
    ))
}
pub async fn picture(raw: String) -> Result<String> {
    let permit = RENDERS.try_acquire().map_err(|_| {
        Error(
            StatusCode::TOO_MANY_REQUESTS,
            "收款码读取繁忙，请稍后重试".into(),
        )
    })?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        render(&raw)
    })
    .await
    .map_err(|_| unavailable("收款码暂不可显示"))?
}
pub async fn own(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>> {
    let (u, row) = {
        let mut tx = a.db.begin().await?;
        let u = auth::user(&mut tx, &h).await?;
        let row = current(&mut tx, &u.id, &id).await?;
        (u, row)
    };
    let raw: String = row.get("qr");
    ensure(!raw.is_empty(), "此方式没有收款码")?;
    let png = picture(raw).await?;
    Ok(Json(
        json!({"owner":u.id,"method":id,"revision":row.get::<i64,_>("revision"),"channel":row.get::<&str,_>("channel"),"mime":"image/png","base64":png}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn bytes(payload: &str) -> Vec<u8> {
        STANDARD.decode(render(payload).unwrap()).unwrap()
    }

    #[test]
    fn codes_round_trip_with_the_same_payment_instruction() {
        for (rail, payload) in [
            ("alipay", "https://qr.alipay.com/QA2026-x"),
            ("wechat", "wxp://Qa_TEST-26"),
            ("wechat", "weixin://wxpay/bizpayurl?pr=Qa2026"),
        ] {
            assert_eq!(extract(&bytes(payload), rail).unwrap(), payload);
        }
        assert!(extract(&bytes("wxp://private-test"), "alipay").is_err());
        assert!(validate("bank", "https://qr.alipay.com/QA2026").is_err());
    }
    #[test]
    fn image_must_contain_one_readable_code() {
        let a = image::load_from_memory(&bytes("wxp://sample-A"))
            .unwrap()
            .to_luma8();
        let b = image::load_from_memory(&bytes("wxp://sample-B"))
            .unwrap()
            .to_luma8();
        let mut sheet = image::GrayImage::from_pixel(a.width() * 2 + 30, a.height(), Luma([255]));
        let png = |sheet: &image::GrayImage| {
            let mut out = vec![];
            image::codecs::png::PngEncoder::new(&mut out)
                .write_image(sheet, sheet.width(), sheet.height(), image::ColorType::L8)
                .unwrap();
            out
        };
        assert!(extract(&png(&sheet), "wechat").is_err());
        image::imageops::replace(&mut sheet, &a, 0, 0);
        image::imageops::replace(&mut sheet, &b, i64::from(a.width() + 30), 0);
        assert!(extract(&png(&sheet), "wechat").is_err());
    }
}
