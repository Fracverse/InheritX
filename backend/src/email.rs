use rand::RngCore;
use tracing::{error, info};

/// Generates a secure 64-character hex verification token (Issue #1129).
pub fn generate_verification_token() -> String {
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// Dispatches verification email via SendGrid or SMTP (Issue #1129).
/// If SENDGRID_API_KEY is configured, sends via SendGrid API; otherwise logs the
/// verification link for testnet/development environments.
pub async fn send_verification_email(email: &str, token: &str) -> Result<(), String> {
    let verification_url = format!(
        "{}/api/beneficiary/verify?token={}",
        std::env::var("API_BASE_URL").unwrap_or_else(|_| "http://localhost:3001".to_string()),
        token
    );

    let sendgrid_key = std::env::var("SENDGRID_API_KEY")
        .ok()
        .filter(|k| !k.is_empty());

    if let Some(api_key) = sendgrid_key {
        let client = reqwest::Client::new();
        let payload = serde_json::json!({
            "personalizations": [{
                "to": [{"email": email}]
            }],
            "from": {"email": std::env::var("SMTP_FROM_EMAIL").unwrap_or_else(|_| "noreply@inheritx.io".to_string())},
            "subject": "Verify Your Beneficiary Identity - InheritX",
            "content": [{
                "type": "text/plain",
                "value": format!("Please verify your beneficiary identity by clicking the following link: {}", verification_url)
            }]
        });

        let res = client
            .post("https://api.sendgrid.com/v3/mail/send")
            .header("Authorization", format!("Bearer {}", api_key))
            .header("Content-Type", "application/json")
            .json(&payload)
            .send()
            .await;

        match res {
            Ok(resp) if resp.status().is_success() => {
                info!(email = %email, "Sent beneficiary verification email via SendGrid");
                Ok(())
            }
            Ok(resp) => {
                let status = resp.status();
                let text = resp.text().await.unwrap_or_default();
                error!(status = %status, body = %text, "SendGrid API failed to send verification email");
                Err(format!("SendGrid error: {}", status))
            }
            Err(e) => {
                error!(error = %e, "HTTP request to SendGrid failed");
                Err(e.to_string())
            }
        }
    } else {
        // Development / Testnet fallback: log token & link
        info!(
            email = %email,
            token = %token,
            verification_url = %verification_url,
            "[DEV/TESTNET] Beneficiary verification email dispatched (SMTP/SendGrid unconfigured)"
        );
        Ok(())
    }
}
