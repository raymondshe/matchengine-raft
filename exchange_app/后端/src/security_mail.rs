use crate::core::*;
use lettre::{
    Address, AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor,
    message::{Mailbox, header::ContentType},
    transport::smtp::{
        authentication::Credentials,
        client::{Certificate, Tls, TlsParameters},
    },
};
use std::{path::PathBuf, str::FromStr, time::Duration};

pub fn canonical(input: &str) -> Result<String> {
    let e = input.trim();
    ensure(
        e.len() <= 254 && !e.is_empty() && !e.chars().any(|c| c.is_control() || c.is_whitespace()),
        "请输入有效邮箱地址",
    )?;
    let addr = Address::from_str(e).map_err(|_| bad("请输入有效邮箱地址"))?;
    ensure(
        addr.user().len() <= 64
            && addr.domain().contains('.')
            && !addr.domain().starts_with('[')
            && addr.domain().split('.').all(|label| !label.is_empty()),
        "请输入有效邮箱地址",
    )?;
    Ok(e.to_lowercase())
}
pub enum Mail {
    Smtp {
        relay: Box<AsyncSmtpTransport<Tokio1Executor>>,
        sender: Mailbox,
    },
    Pickup(PathBuf),
    Disabled,
}
impl Mail {
    pub fn load(debug_mailbox: Option<PathBuf>) -> Result<Self> {
        if let Ok(host) = std::env::var("EXCHANGE_SMTP_HOST") {
            let sender = std::env::var("EXCHANGE_MAIL_FROM")
                .map_err(|_| bad("请配置邮件发件地址"))?
                .parse::<Mailbox>()
                .map_err(|_| bad("邮件发件地址无效"))?;
            let starttls = match std::env::var("EXCHANGE_SMTP_TLS").as_deref() {
                Ok("starttls") => true,
                Ok("implicit") | Err(_) => false,
                _ => return Err(bad("SMTP TLS 模式须为 implicit 或 starttls")),
            };
            let mut config = if starttls {
                AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&host)
            } else {
                AsyncSmtpTransport::<Tokio1Executor>::relay(&host)
            }
            .map_err(|_| bad("SMTP 主机无效"))?;
            if let Some(path) = std::env::var_os("EXCHANGE_SMTP_CA_FILE") {
                let pem = std::fs::read(path).map_err(|_| bad("SMTP 根证书文件不可读"))?;
                let pem = Certificate::from_pem(&pem).map_err(|_| bad("SMTP 根证书格式无效"))?;
                let tls = TlsParameters::builder(host.clone())
                    .add_root_certificate(pem)
                    .build()
                    .map_err(|_| bad("SMTP TLS 验证配置无效"))?;
                config = config.tls(if starttls {
                    Tls::Required(tls)
                } else {
                    Tls::Wrapper(tls)
                });
            }
            if let Ok(port) = std::env::var("EXCHANGE_SMTP_PORT") {
                config = config.port(port.parse().map_err(|_| bad("SMTP 端口无效"))?);
            }
            if let Ok(user) = std::env::var("EXCHANGE_SMTP_USER") {
                let pass =
                    std::env::var("EXCHANGE_SMTP_PASSWORD").map_err(|_| bad("未配置 SMTP 凭据"))?;
                config = config.credentials(Credentials::new(user, pass));
            }
            return Ok(Self::Smtp {
                relay: Box::new(config.timeout(Some(Duration::from_secs(10))).build()),
                sender,
            });
        }
        if let Some(dir) = std::env::var_os("EXCHANGE_MAIL_PICKUP")
            .map(PathBuf::from)
            .or(debug_mailbox)
        {
            ensure(dir.is_absolute(), "开发信箱需要绝对目录")?;
            std::fs::create_dir_all(&dir).map_err(|_| bad("无法打开开发信箱"))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let meta = std::fs::symlink_metadata(&dir).map_err(|_| bad("无法读取开发信箱"))?;
                ensure(meta.is_dir() && !meta.is_symlink(), "开发信箱须为本机目录")?;
                std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
                    .map_err(|_| bad("无法保护开发信箱"))?;
            }
            return Ok(Self::Pickup(dir));
        }
        Ok(Self::Disabled)
    }
    pub fn mode(&self) -> &'static str {
        match self {
            Self::Smtp { .. } => "smtp",
            Self::Pickup(_) => "local-mailbox",
            Self::Disabled => "unconfigured",
        }
    }
    pub async fn deliver(
        &self,
        app: &App,
        id: &str,
        email: &str,
        purpose: &str,
        code: &str,
    ) -> Result<()> {
        let action = match purpose {
            "register" => "注册账户",
            "device" => "授权更换登录设备",
            "recover" => "重置密码并更换登录设备",
            "password" => "在当前登录设备更换密码",
            "authenticator_enable" => "在当前设备绑定验证器",
            "authenticator_remove" => "在当前设备解除验证器绑定",
            "authenticator_reset" => "用离线恢复凭据解除验证器绑定",
            "migrate" => "绑定登录邮箱",
            "disable" => "紧急停用账户并撤回挂单",
            "protection_help" => "进入账户停用专属客服会话",
            "restore" => "恢复已停用账户并重设密码",
            _ => return Err(bad("验证用途无效")),
        };
        let body = format!(
            "你正在{action}。\r\n\r\n验证码 {code}\r\n\r\n验证码在 10 分钟内仅可使用一次，只适用于发起申请的设备。未发起此操作时请忽略此邮件。"
        );
        self.send(app, id, email, action, body).await
    }

    pub async fn release(
        &self,
        app: &App,
        id: &str,
        email: &str,
        summary: &str,
        code: &str,
    ) -> Result<()> {
        let body = format!(
            "你正在确认 C2C 放币。\r\n{summary}\r\n\r\n验证码 {code}\r\n\r\n请先在收款账户核实实际到账。验证码限当前设备和本笔订单使用，10 分钟有效。"
        );
        self.send(app, id, email, "C2C 放币确认", body).await
    }

    pub async fn withdrawal(
        &self,
        app: &App,
        id: &str,
        email: &str,
        summary: &str,
        code: &str,
    ) -> Result<()> {
        let body = format!(
            "请核对本次链上提币。\r\n{summary}\r\n\r\n验证码 {code}\r\n\r\n验证码仅供本笔提币和当前登录设备使用，有效期 10 分钟。"
        );
        self.send(app, id, email, "链上提币确认", body).await
    }
    pub(crate) async fn send(
        &self,
        app: &App,
        id: &str,
        email: &str,
        action: &str,
        body: String,
    ) -> Result<()> {
        let body = crate::auth::mail_code::prepare(app, email, body).await?;
        self.transmit(id, email, action, body).await
    }
    pub(crate) async fn transmit(
        &self,
        id: &str,
        email: &str,
        action: &str,
        prepared: crate::auth::mail_code::MailBody,
    ) -> Result<()> {
        let body = prepared.into_string();
        match self {
            Self::Disabled => Err(unavailable("尚未配置邮箱投递，请联系平台服务人员")),
            Self::Smtp { relay, sender } => {
                let msg = Message::builder()
                    .message_id(Some(format!("<{id}@notify.exchange.invalid>")))
                    .from(sender.clone())
                    .to(email.parse().map_err(|_| bad("邮箱格式无效"))?)
                    .subject(format!("交易平台 · {}", action))
                    .header(ContentType::TEXT_PLAIN)
                    .body(body)
                    .map_err(|_| bad("邮件格式无效"))?;
                relay
                    .send(msg)
                    .await
                    .map_err(|_| unavailable("验证邮件暂未送达，请稍后重试"))?;
                Ok(())
            }
            Self::Pickup(dir) => {
                let subject = match action {
                    "逐仓资产负债比预警" => "Isolated margin risk alert",
                    "逐仓已触及强平线" => "Isolated margin liquidation threshold reached",
                    "C2C 申诉进度" => "C2C escrow appeal update",
                    "C2C 取消进度" => "C2C cancellation update",
                    "C2C 放币确认" => "C2C escrow release verification",
                    "C2C 卖方核收提醒" => "C2C seller payment verification reminder",
                    "链上提币确认" => "Withdrawal verification",
                    "站内退款确认" => "Internal refund verification",
                    "站内付款确认" => "Internal payment verification",
                    "账户安全活动通知" => "Account security activity",
                    "设置邮件防钓鱼码" | "更换邮件防钓鱼码" => {
                        "Email anti-phishing code verification"
                    }
                    "个人账单已生成" => "Account statement ready",
                    _ => "Device verification",
                };
                let body = format!(
                    "From: no-reply@exchange.invalid\r\nTo: {email}\r\nSubject: {subject}\r\nMessage-ID: <{id}@notify.exchange.invalid>\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=UTF-8\r\nContent-Transfer-Encoding: 8bit\r\n\r\n{body}\r\n"
                );
                let path = dir.join(format!("{id}.eml"));
                let temp = dir.join(format!(".{}.tmp", crate::core::id()));
                #[cfg(unix)]
                let mailbox_dir = dir.clone();
                tokio::task::spawn_blocking(move || {
                    use std::io::Write;
                    let mut op = std::fs::OpenOptions::new();
                    op.write(true).create_new(true);
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::OpenOptionsExt;
                        op.mode(0o600);
                    }
                    let mut file = op
                        .open(&temp)
                        .map_err(|_| unavailable("开发信箱写入失败"))?;
                    let publish = (|| -> std::io::Result<()> {
                        file.write_all(body.as_bytes())?;
                        file.sync_all()?;
                        match std::fs::hard_link(&temp, &path) {
                            Err(e)
                                if e.kind() == std::io::ErrorKind::AlreadyExists
                                    && std::fs::read(&path)? == body.as_bytes() =>
                            {
                                Ok(())
                            }
                            result => result,
                        }?;
                        // Persist the visible message name before acknowledging local delivery.
                        #[cfg(unix)]
                        std::fs::File::open(mailbox_dir)?.sync_all()?;
                        Ok(())
                    })();
                    let _ = std::fs::remove_file(temp);
                    publish.map_err(|_| unavailable("开发信箱写入失败"))
                })
                .await
                .map_err(|_| unavailable("开发信箱写入中断"))?
            }
        }
    }
}
