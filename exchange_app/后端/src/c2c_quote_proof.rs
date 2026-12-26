use crate::core::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::hmac;
use serde::{Serialize, de::DeserializeOwned};

pub fn session_binding(app: &App, h: &axum::http::HeaderMap) -> Result<String> {
    Ok(hex::encode(
        hmac::sign(
            &app.market_cursor_key,
            format!("c2c-offer-session/{}", crate::auth::secret(h)?).as_bytes(),
        )
        .as_ref(),
    ))
}

pub fn payment_tag(
    key: &hmac::Key,
    quote: &str,
    instructions: &str,
    method: Option<&crate::c2c_payees::Selection>,
) -> Result<String> {
    let msg = serde_json::to_vec(&("c2c-offer-receiving-v1", quote, instructions, method))
        .map_err(|_| bad("无法核对收款资料"))?;
    Ok(hex::encode(hmac::sign(key, &msg).as_ref()))
}

pub struct Signer<'a> {
    pub key: &'a hmac::Key,
    pub scope: &'a str,
    pub environment: &'a str,
    pub owner: &'a str,
    pub session: &'a str,
}
impl Signer<'_> {
    fn envelope(&self, body: &[u8]) -> Vec<u8> {
        let mut message = format!(
            "{}\0{}\0{}\0{}\0",
            self.scope, self.environment, self.owner, self.session
        )
        .into_bytes();
        message.extend_from_slice(body);
        message
    }
    pub fn seal<T: Serialize>(&self, terms: &T) -> Result<String> {
        let body = serde_json::to_vec(terms).map_err(|_| bad("无法生成报价"))?;
        let tag = hmac::sign(self.key, &self.envelope(&body));
        Ok(format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(body),
            URL_SAFE_NO_PAD.encode(tag.as_ref())
        ))
    }
    pub fn open<T: DeserializeOwned>(&self, token: &str) -> Result<T> {
        let invalid = || bad("报价与当前账户、设备或条款不符，请重新获取报价");
        let (body, tag) = token.split_once('.').ok_or_else(invalid)?;
        let body = URL_SAFE_NO_PAD.decode(body).map_err(|_| invalid())?;
        let tag = URL_SAFE_NO_PAD.decode(tag).map_err(|_| invalid())?;
        hmac::verify(self.key, &self.envelope(&body), &tag).map_err(|_| invalid())?;
        serde_json::from_slice(&body).map_err(|_| invalid())
    }
}
