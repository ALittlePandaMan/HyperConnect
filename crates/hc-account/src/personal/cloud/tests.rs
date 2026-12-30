use super::*;
use reqwest::cookie::Jar;

fn fresh_challenge() -> Challenge {
    Challenge {
        code: 0,
        timeout: Some(300),
        login_url: Some(
            "https://cn1.account.xiaomi.com/longPolling/login?dc=cn1&sid=micloud&ticket=example"
                .into(),
        ),
        lp: Some("https://cn1.lp.account.xiaomi.com/lp/s?k=example".into()),
    }
}

#[test]
fn find_sign_in_requires_its_own_callback_and_service() {
    let mut challenge = fresh_challenge();
    challenge.login_url = challenge
        .login_url
        .map(|u| u.replace("sid=micloud", "sid=i.mi.com"));
    assert!(
        challenge
            .session(Instant::now(), Service::Find.name())
            .is_ok()
    );
    let find = format!("{FIND_RETURN}?ticket=fixture&sid=i.mi.com");
    assert!(service_return(&find, Service::Find).is_ok());
    assert!(service_return(&find, Service::Cloud).is_err());
    assert!(service_return(&format!("{RETURN}?ticket=fixture"), Service::Find).is_err());
}

#[test]
fn service_and_callback_are_bound_to_the_requested_login() {
    let mut setup = Setup {
        sid: "micloud".into(),
        qs: "test".into(),
        sign: "test".into(),
        service_param: "test".into(),
        callback: RETURN.into(),
    };
    setup.validate(Service::Cloud).unwrap();
    assert!(setup.validate(Service::Passport).is_err());
    setup.sid = "passport".into();
    assert!(setup.validate(Service::Cloud).is_err());
    assert!(setup.validate(Service::Passport).is_err());
    setup.callback = ACCOUNT.into();
    setup.validate(Service::Passport).unwrap();
    setup.sid = "micloud".into();
    assert!(setup.validate(Service::Cloud).is_err());
    let now = Instant::now();
    assert!(
        fresh_challenge()
            .session(now, Service::Cloud.name())
            .is_ok()
    );
    assert!(
        fresh_challenge()
            .session(now, Service::Passport.name())
            .is_err()
    );
    for sid in ["passport", "other", "micloud&sid=passport", ""] {
        let mut c = fresh_challenge();
        c.login_url = c.login_url.map(|x| x.replace("micloud", sid));
        assert!(c.session(now, Service::Cloud.name()).is_err());
    }
}

#[test]
fn no_redirect_or_retargeting_and_no_implicit_service_downgrade() {
    let sample = format!("{RETURN}?ticket=example");
    assert!(return_url(&sample).is_ok());
    for bad in [
        sample.replace("https:", "http:"),
        sample.replace(".net/", ".net.localhost/"),
        sample.replace("api.", "another."),
        sample.replace(".net/", ".net:443/"),
        sample.replace("//", "//user@"),
        sample.replace("/sts", "/other/../sts"),
        sample.replace("/sts", "/sts/next"),
        sample.replace("/sts", "/sts\\other"),
        format!("{sample}#x"),
        format!("{sample}&ticket=b"),
        format!("{sample}&%74icket=b"),
        format!("{sample}&sid=passport"),
        format!("{sample}&redirect_uri=elsewhere"),
        format!("{sample}&_userIdNeedEncrypt=false"),
        format!("{sample}&clientSign="),
        format!("{RETURN}?ticket="),
        format!("{RETURN}?other=example"),
    ] {
        assert!(return_url(&bad).is_err());
    }
}

#[test]
fn phone_confirmation_requires_the_matching_account_service_and_security_status() {
    let now = Instant::now();
    for decision in [
        r#"{"code":0,"userId":"1234567","sid":"passport"}"#,
        r#"{"code":0,"userId":"1234567","notificationUrl":"https://example.invalid"}"#,
        r#"{"code":0,"userId":"1234567","securityStatus":2}"#,
        r#"{"code":0,"userId":123}"#,
        r#"{"code":-1,"userId":1234567}"#,
    ] {
        let v: Decision = serde_json::from_str(decision).unwrap();
        assert!(v.accept(now).is_err());
    }
    let v: Decision = serde_json::from_str(r#"{"code":0,"userId":"1234567"}"#).unwrap();
    assert!(v.accept(now).is_err());
}

#[test]
fn challenge_is_required_once_and_never_overwrites_provider_proof() {
    let now = Instant::now();
    let decision = |extra: &str| {
        serde_json::from_value::<Decision>(serde_json::json!({
            "code":0,"sid":"micloud","userId":"1234567",
            "location":format!("{RETURN}?ticket=fixture{extra}"),
            "nonce":"42","ssecurity":"test-only"
        }))
        .unwrap()
    };
    let (_, url, _) = decision("").accept(now).unwrap();
    assert!(one_field(&url, "clientSign", None));
    assert!(one_field(&url, "_userIdNeedEncrypt", Some("true")));
    let (_, url, _) = decision("&clientSign=provided&_userIdNeedEncrypt=true")
        .accept(now)
        .unwrap();
    assert!(one_field(&url, "clientSign", Some("provided")));
    assert!(one_field(&url, "_userIdNeedEncrypt", Some("true")));
    let mut no_proof = decision("");
    no_proof.challenge = None;
    assert!(no_proof.accept(now).is_err());
    let mut no_nonce = decision("");
    no_nonce.nonce = None;
    assert!(no_nonce.accept(now).is_err());
    let mut ambiguous = decision("");
    ambiguous.nonce = Some(Nonce::Text("042".into()));
    assert!(ambiguous.accept(now).is_err());
}

#[test]
fn service_receipt_never_treats_confirmation_as_gallery_access() {
    for body in [
        r#"{"code":0,"notificationUrl":"https://example.invalid"}"#,
        r#"{"code":0,"securityStatus":1}"#,
        r#"{"code":11009}"#,
        r#"{"code":401}"#,
    ] {
        assert!(
            serde_json::from_str::<Receipt>(body)
                .unwrap()
                .check()
                .is_err()
        );
    }
    assert!(
        serde_json::from_str::<Receipt>(r#"{"code":0}"#)
            .unwrap()
            .check()
            .is_ok()
    );
    assert!(receipt_body(b"").unwrap().is_none());
    assert!(receipt_body(b"ok").unwrap().is_none());
    assert!(receipt_body(b"<html>verify</html>").is_err());
    assert!(
        receipt_body(br#"{"result":"error"}"#)
            .unwrap()
            .unwrap()
            .check()
            .is_err()
    );
    assert!(
        receipt_body(br#"{"status":1,"securityStatus":1}"#)
            .unwrap()
            .unwrap()
            .check()
            .is_err()
    );
}

#[test]
fn session_presence_requires_matching_domain_path_and_cookie_name() {
    let jar = Jar::default();
    let origin = Url::parse(RETURN).unwrap();
    let alt = Url::parse("https://galleryapi.micloud.xiaomi.net/").unwrap();
    let unrelated = Url::parse("https://example.invalid/").unwrap();
    jar.add_cookie_str("other=example; Secure", &origin);
    assert!(!session_for(&jar, &origin));
    jar.add_cookie_str("serviceToken=; Secure; Path=/", &origin);
    assert!(!session_for(&jar, &origin));
    jar.add_cookie_str("serviceToken=only-local; Secure; Path=/sts", &origin);
    assert!(session_for(&jar, &origin));
    assert!(!session_for(&jar, &alt));
    jar.add_cookie_str(
        "micloud_serviceToken=test; Domain=micloud.xiaomi.net; Path=/; Secure",
        &origin,
    );
    assert!(session_for(&jar, &alt));
    assert!(!session_for(&jar, &unrelated));
}

#[tokio::test]
async fn pre_cancelled_does_not_start_cloud_login() {
    let (tx, mut statuses) = watch::channel(Status::Requesting);
    let (_stop, stop) = watch::channel(true);
    run_gallery_login(tx, stop, None).await;
    assert!(statuses.changed().await.is_err());
    assert_eq!(*statuses.borrow(), Status::Requesting);
}
