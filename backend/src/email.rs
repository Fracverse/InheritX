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
            .header("Authorization", format!("Bearer {api_key}"))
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
                Err(format!("SendGrid error: {status}"))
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

/// Dispatch a business succession invitation. Invitation tokens are never
/// logged or returned to the owner; delivery must be configured for this flow.
pub async fn send_successor_invitation(
    email: &str,
    successor_name: &str,
    token: &str,
    plan_id: uuid::Uuid,
) -> Result<(), String> {
    let Some(api_key) = std::env::var("SENDGRID_API_KEY")
        .ok()
        .filter(|key| !key.is_empty())
    else {
        return Err("successor invitation delivery is not configured".to_string());
    };
    let base_url =
        std::env::var("API_BASE_URL").unwrap_or_else(|_| "http://localhost:3001".to_string());
    let endpoint = format!("{base_url}/api/succession-invitations/respond");
    let frontend_url =
        std::env::var("FRONTEND_BASE_URL").unwrap_or_else(|_| "http://localhost:3000".to_string());
    let invitation_url = format!("{frontend_url}/asset-owner/succession-invitations#token={token}");
    let from =
        std::env::var("SENDGRID_FROM_EMAIL").unwrap_or_else(|_| "noreply@inheritx.app".to_string());
    let client = reqwest::Client::new();
    let response = client
        .post("https://api.sendgrid.com/v3/mail/send")
        .bearer_auth(api_key)
        .json(&serde_json::json!({
            "personalizations": [{
                "to": [{"email": email}],
                "subject": "You have been named as a business successor"
            }],
            "from": {"email": from},
            "content": [{"type": "text/plain", "value": format!(
                "Hello {successor_name}, you have been invited to respond to business succession plan {plan_id}. Sign in with the wallet linked to this invitation, then review the business, owner, assets, and expiry at {invitation_url}. The page submits your explicit accept or decline decision to {endpoint}. This invitation expires in seven days."
            )}]
        }))
        .send()
        .await
        .map_err(|err| err.to_string())?;
    if response.status().is_success() {
        info!(email = %email, "Sent business successor invitation");
        Ok(())
    } else {
        let status = response.status();
        error!(%status, "Failed to send business successor invitation");
        Err(format!("SendGrid error: {status}"))
    }
}

/// Notifies an assigned guardian that their signed wallet decision is needed
/// for a time-limited Business Succession approval request.
pub async fn send_guardian_approval_request(
    email: &str,
    guardian_name: &str,
    plan_id: uuid::Uuid,
    request_id: uuid::Uuid,
    expires_at: chrono::DateTime<chrono::Utc>,
) -> Result<(), String> {
    let api_key = std::env::var("SENDGRID_API_KEY")
        .ok()
        .filter(|key| !key.is_empty())
        .ok_or_else(|| "guardian notification delivery is not configured".to_string())?;
    let frontend_url =
        std::env::var("FRONTEND_BASE_URL").unwrap_or_else(|_| "http://localhost:3000".to_string());
    let review_url = format!("{frontend_url}/asset-owner/business-plans/{plan_id}");
    let from =
        std::env::var("SENDGRID_FROM_EMAIL").unwrap_or_else(|_| "noreply@inheritx.app".to_string());
    let client = reqwest::Client::new();
    let response = client
        .post("https://api.sendgrid.com/v3/mail/send")
        .bearer_auth(api_key)
        .json(&serde_json::json!({
            "personalizations": [{
                "to": [{"email": email}],
                "subject": "Business succession approval requested"
            }],
            "from": {"email": from},
            "content": [{
                "type": "text/plain",
                "value": format!(
                    "Hello {guardian_name}, you have been assigned an approval request for Business Succession plan {plan_id}. Review the plan at {review_url}, then submit your approve or reject decision using your assigned wallet before {}. Request reference: {request_id}.",
                    expires_at.to_rfc3339()
                )
            }]
        }))
        .send()
        .await
        .map_err(|error| error.to_string())?;
    if response.status().is_success() {
        info!(%request_id, "Sent Business Succession guardian approval notification");
        Ok(())
    } else {
        let status = response.status();
        error!(%status, %request_id, "Failed to send Business Succession guardian approval notification");
        Err(format!("SendGrid error: {status}"))
    }
}
