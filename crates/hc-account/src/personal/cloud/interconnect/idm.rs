//! Native Mi Connect requests. Only this program's own service authorization
//! is accepted. The URL, resource and data schema are fixed internally.
//! See THIRD_PARTY_NOTICES.md for protocol references.
use super::*;
use ring::{
    aead,
    rand::{SecureRandom, SystemRandom},
};
use std::time::{SystemTime, UNIX_EPOCH};

const IDM: &str = "https://idm.api.io.mi.com/app";
const ISSUER: &str = "/appgateway/miot/miconnect_server/MiconnectService/common/lv2Cert";
#[cfg(windows)]
const DEVICE: &str = "/appgateway/miot/miconnect_server/MiconnectService/common/lyra/getCert";
const MAX_RESPONSE: usize = 48 * 1024;

pub(super) struct Request {
    key: aead::LessSafeKey,
    body: Zeroizing<String>,
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut out = [0; N];
    SystemRandom::new()
        .fill(&mut out)
        .map_err(|_| Failure::Invalid)?;
    Ok(out)
}

impl Request {
    fn create(secret: &SessionSecret, path: &str, data: &[u8]) -> Result<Self> {
        let minute = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| Failure::Invalid)?
            .as_secs()
            / 60;
        let minute = u32::try_from(minute).map_err(|_| Failure::Invalid)?;
        let mut nonce = random::<12>()?;
        nonce[8..].copy_from_slice(&minute.to_be_bytes());
        let mut input = Zeroizing::new(
            STANDARD
                .decode(secret.0.as_bytes())
                .map_err(|_| Failure::Invalid)?,
        );
        if !matches!(input.len(), 16 | 32) || data.is_empty() || data.len() > 8192 {
            return Err(Failure::Invalid);
        }
        input.extend_from_slice(&nonce);
        let material = digest::digest(&digest::SHA256, &input);
        let key = aead::LessSafeKey::new(
            aead::UnboundKey::new(&aead::AES_256_GCM, material.as_ref())
                .map_err(|_| Failure::Invalid)?,
        );
        let iv = random::<12>()?;
        let mut wrapped = data.to_vec();
        key.seal_in_place_append_tag(
            aead::Nonce::assume_unique_for_key(iv),
            aead::Aad::empty(),
            &mut wrapped,
        )
        .map_err(|_| Failure::Invalid)?;
        let encoded = STANDARD.encode([iv.as_slice(), &wrapped].concat());
        let tag: String = random::<10>()?
            .into_iter()
            .map(|n| char::from(b'a' + n % 26))
            .collect();
        let mut signature = digest::Context::new(&digest::SHA256);
        signature.update(format!("POST&{path}&data={encoded}&rc4_hash__={tag}&").as_bytes());
        signature.update(Zeroizing::new(STANDARD.encode(material)).as_bytes());
        let body = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("_nonce", &STANDARD.encode(nonce))
            .append_pair("data", &encoded)
            .append_pair("rc4_hash__", &tag)
            .append_pair("signature", &STANDARD.encode(signature.finish()))
            .finish();
        Ok(Self {
            key,
            body: Zeroizing::new(body),
        })
    }

    fn decode(&self, raw: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
        if raw.is_empty() || raw.len() > MAX_RESPONSE {
            return Err(Failure::Invalid);
        }
        // A plaintext error can carry a server status, never a successful identity.
        if raw.trim_ascii().starts_with(b"{") {
            #[derive(Deserialize)]
            struct ErrorBody {
                code: i32,
            }
            let code = serde_json::from_slice::<ErrorBody>(raw)
                .map_err(|_| Failure::Invalid)?
                .code;
            #[cfg(test)]
            println!("interconnect stage=plaintext code={code}");
            return Err(if code == 0 {
                Failure::Invalid
            } else {
                Failure::AccountResponse(code)
            });
        }
        let mut response = Zeroizing::new(
            STANDARD
                .decode(raw.trim_ascii())
                .map_err(|_| Failure::Invalid)?,
        );
        if response.len() <= 12 + 16 {
            return Err(Failure::Invalid);
        }
        let (iv, ciphertext) = response.split_at_mut(12);
        let nonce = aead::Nonce::try_assume_unique_for_key(iv).map_err(|_| Failure::Invalid)?;
        let clear = self
            .key
            .open_in_place(nonce, aead::Aad::empty(), ciphertext)
            .map_err(|_| Failure::Invalid)?;
        #[cfg(test)]
        println!("interconnect stage=authenticated_reply");
        #[derive(Deserialize)]
        struct Response<'a> {
            code: i32,
            #[serde(borrow)]
            result: Option<Cert<'a>>,
        }
        #[derive(Deserialize)]
        struct Cert<'a> {
            #[serde(borrow)]
            cert: std::borrow::Cow<'a, str>,
        }
        let envelope: Response = serde_json::from_slice(clear).map_err(|_| Failure::Invalid)?;
        #[cfg(test)]
        println!(
            "interconnect stage=parsed code={} has_result={}",
            envelope.code,
            envelope.result.is_some()
        );
        if envelope.code != 0 {
            return Err(Failure::AccountResponse(envelope.code));
        }
        let cert = envelope.result.ok_or(Failure::Invalid)?.cert;
        if cert.len() > 16384 {
            return Err(Failure::Invalid);
        }
        let encoded = cert
            .trim()
            .strip_prefix("-----BEGIN CERTIFICATE-----")
            .and_then(|v| v.strip_suffix("-----END CERTIFICATE-----"))
            .ok_or(Failure::Invalid)?;
        let encoded = Zeroizing::new(encoded.lines().map(str::trim).collect::<String>());
        let der = Zeroizing::new(
            STANDARD
                .decode(encoded.as_bytes())
                .map_err(|_| Failure::Invalid)?,
        );
        if der.is_empty() {
            return Err(Failure::Invalid);
        }
        #[cfg(test)]
        println!("interconnect stage=decoded");
        Ok(der)
    }
}

impl NativeClient {
    #[cfg(windows)]
    pub(super) async fn request_pc(
        &self,
        request: &enrollment::Enrollment,
    ) -> Result<Zeroizing<Vec<u8>>> {
        let csr = STANDARD.encode(request.csr_der());
        let mut pem = String::from("-----BEGIN CERTIFICATE REQUEST-----\n");
        for line in csr.as_bytes().chunks(64) {
            pem.push_str(std::str::from_utf8(line).map_err(|_| Failure::Invalid)?);
            pem.push('\n');
        }
        pem.push_str("-----END CERTIFICATE REQUEST-----\n");
        let mut data = Zeroizing::new(
            serde_json::to_vec(&serde_json::json!({
                "did":request.device_id(), "deviceType":request.device_type(),"csr":pem
            }))
            .map_err(|_| Failure::Invalid)?,
        );
        data.push(b'\n');
        self.certificate(DEVICE, &data).await
    }
    pub(super) async fn issuer(&self) -> Result<Zeroizing<Vec<u8>>> {
        self.certificate(ISSUER, b"{}").await
    }
    async fn certificate(&self, path: &'static str, data: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
        if Instant::now() >= self.deadline {
            return Err(Failure::SessionExpired);
        }
        let mut request = Request::create(&self.proof, path, data)?;
        let mut response = self
            .client
            .post(format!("{IDM}{path}"))
            .header(
                "User-Agent",
                concat!("HyperConnect-RS/", env!("CARGO_PKG_VERSION"), " IDM"),
            )
            .header(reqwest::header::COOKIE, self.credential.for_idm()?)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .header("X-XIAOMI-PROTOCAL-FLAG", "PROTOCAL-HTTPS")
            .header("MIOT-ENCRYPT-ALGORITHM", "ENCRYPT-AES")
            .header("SHA-ALGORITHM", "HASH-SHA256")
            .body(std::mem::take(&mut *request.body))
            .send()
            .await
            .map_err(|_| Failure::Network)?;
        #[cfg(test)]
        println!(
            "interconnect stage={} http={}",
            if path == ISSUER { "issuer" } else { "device" },
            response.status().as_u16()
        );
        match response.status().as_u16() {
            200 => {}
            401 | 403 => return Err(Failure::Denied),
            _ => return Err(Failure::Network),
        }
        let mut buf = Zeroizing::new(Vec::new());
        while let Some(chunk) = response.chunk().await.map_err(|_| Failure::Network)? {
            if buf.len().saturating_add(chunk.len()) > MAX_RESPONSE {
                return Err(Failure::Invalid);
            }
            buf.extend_from_slice(&chunk)
        }
        request.decode(&buf)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> Request {
        Request::create(
            &SessionSecret(Zeroizing::new(STANDARD.encode([1; 16]))),
            ISSUER,
            b"{}",
        )
        .unwrap()
    }
    #[test]
    fn unique_requests_and_no_plaintext_success() {
        let a = fixture();
        let b = fixture();
        assert!(a.body != b.body);
        assert_eq!(url::form_urlencoded::parse(a.body.as_bytes()).count(), 4);
        for invalid in [
            b"".as_slice(),
            b"e30=",
            br#"{"code":0,"result":{"cert":"test"}}"#,
            b"error",
        ] {
            assert!(a.decode(invalid).is_err());
        }
        assert!(matches!(
            a.decode(br#"{"code":37}"#),
            Err(Failure::AccountResponse(37))
        ));
    }
    #[test]
    fn reply_must_belong_to_its_request() {
        let request = fixture();
        let iv = random::<12>().unwrap();
        let mut out=br#"{"code":0,"result":{"cert":"-----BEGIN CERTIFICATE-----\nAQID\n-----END CERTIFICATE-----"}}"#.to_vec();
        request
            .key
            .seal_in_place_append_tag(
                aead::Nonce::assume_unique_for_key(iv),
                aead::Aad::empty(),
                &mut out,
            )
            .unwrap();
        let encoded = STANDARD.encode([iv.as_slice(), &out].concat());
        assert!(fixture().decode(encoded.as_bytes()).is_err());
        assert_eq!(&**request.decode(encoded.as_bytes()).unwrap(), &[1, 2, 3]);
    }
}
