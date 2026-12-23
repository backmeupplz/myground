use aws_sdk_s3::error::{ProvideErrorMetadata, SdkError};
use serde::Deserialize;
use serde::Serialize;
use utoipa::ToSchema;

use crate::config::BackupConfig;
use crate::error::AppError;

/// Admin AWS credentials provided by the user — `Deserialize` only, never `Serialize`.
#[derive(Debug, Deserialize, ToSchema)]
pub struct AwsSetupRequest {
    pub access_key: String,
    pub secret_key: String,
    pub region: String,
}

/// Result of automatic S3 + IAM setup.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct AwsSetupResult {
    pub bucket_name: String,
    pub repository: String,
    pub s3_access_key: String,
    pub s3_secret_key: String,
    pub iam_user_name: String,
}

const IAM_USER_NAME: &str = "myground-backup";

/// Create an S3 bucket and restricted IAM user for backups.
///
/// The caller provides temporary admin credentials; this function creates:
/// 1. An S3 bucket `myground-backups-{random}`
/// 2. An IAM user `myground-backup` with a policy scoped to that bucket
/// 3. An access key for the restricted user
///
/// Admin credentials are dropped when this function returns.
pub async fn setup_s3_backup(req: AwsSetupRequest) -> Result<AwsSetupResult, AppError> {
    if req.access_key.trim().is_empty() {
        return Err(AppError::Invalid("AWS access key is required".into()));
    }
    if req.secret_key.trim().is_empty() {
        return Err(AppError::Invalid("AWS secret key is required".into()));
    }
    if req.region.trim().is_empty() {
        return Err(AppError::Invalid("AWS region is required".into()));
    }

    let creds = aws_sdk_s3::config::Credentials::new(
        &req.access_key,
        &req.secret_key,
        None,
        None,
        "myground-admin",
    );
    let region = aws_sdk_s3::config::Region::new(req.region.clone());

    // Use aws_config loader so the SDK gets a proper HTTP client,
    // but override credentials and region (never use env/profile).
    let sdk_config = aws_config::defaults(aws_config::BehaviorVersion::latest())
        .no_credentials() // disable env/profile fallback first
        .credentials_provider(creds) // then set our explicit creds
        .region(region)
        .load()
        .await;

    let s3 = aws_sdk_s3::Client::new(&sdk_config);
    let iam = aws_sdk_iam::Client::new(&sdk_config);

    let bucket_name = create_bucket(&s3, &req.region).await?;
    create_iam_user(&iam).await?;
    attach_bucket_policy(&iam, &bucket_name).await?;
    let (access_key, secret_key) = create_access_key(&iam).await?;

    let repository = format!("s3:https://s3.{}.amazonaws.com/{}", req.region, bucket_name);

    Ok(AwsSetupResult {
        bucket_name,
        repository,
        s3_access_key: access_key,
        s3_secret_key: secret_key,
        iam_user_name: IAM_USER_NAME.to_string(),
    })
}

/// Try to create a bucket, retrying up to 3 times with new random names.
async fn create_bucket(s3: &aws_sdk_s3::Client, region: &str) -> Result<String, AppError> {
    use rand::Rng;

    for attempt in 0..3 {
        let suffix: u32 = rand::rng().random();
        let name = format!("myground-backups-{:08x}", suffix);

        let mut builder = s3.create_bucket().bucket(&name);

        // us-east-1 must NOT have a LocationConstraint
        if region != "us-east-1" {
            let constraint = aws_sdk_s3::types::BucketLocationConstraint::from(region);
            let location = aws_sdk_s3::types::CreateBucketConfiguration::builder()
                .location_constraint(constraint)
                .build();
            builder = builder.create_bucket_configuration(location);
        }

        match builder.send().await {
            Ok(_) => return Ok(name),
            Err(err) => {
                let service_err = err.as_service_error();
                if let Some(e) = service_err {
                    let code = e.meta().code().unwrap_or_default();
                    if code == "BucketAlreadyOwnedByYou" {
                        return Ok(name);
                    }
                    if code == "BucketAlreadyExists" {
                        if attempt < 2 {
                            continue;
                        }
                        return Err(AppError::Io(
                            "Failed to create bucket after 3 attempts (name collisions)".into(),
                        ));
                    }
                }
                return Err(AppError::Io(format!("Failed to create S3 bucket: {err}")));
            }
        }
    }
    unreachable!()
}

/// Create the restricted IAM user, skipping if it already exists.
async fn create_iam_user(iam: &aws_sdk_iam::Client) -> Result<(), AppError> {
    match iam.create_user().user_name(IAM_USER_NAME).send().await {
        Ok(_) => Ok(()),
        Err(err) => {
            let code = err
                .as_service_error()
                .and_then(|e| e.meta().code())
                .unwrap_or_default();
            if code == "EntityAlreadyExists" {
                return Ok(());
            }
            Err(AppError::Io(format!("Failed to create IAM user: {err}")))
        }
    }
}

/// Attach an inline policy granting access to only the specified bucket.
async fn attach_bucket_policy(iam: &aws_sdk_iam::Client, bucket: &str) -> Result<(), AppError> {
    let policy = serde_json::json!({
        "Version": "2012-10-17",
        "Statement": [
            {
                "Effect": "Allow",
                "Action": [
                    "s3:ListBucket",
                    "s3:GetBucketLocation"
                ],
                "Resource": format!("arn:aws:s3:::{bucket}")
            },
            {
                "Effect": "Allow",
                "Action": [
                    "s3:GetObject",
                    "s3:PutObject",
                    "s3:DeleteObject",
                    "s3:RestoreObject"
                ],
                "Resource": format!("arn:aws:s3:::{bucket}/*")
            }
        ]
    });

    iam.put_user_policy()
        .user_name(IAM_USER_NAME)
        .policy_name("myground-backup-policy")
        .policy_document(policy.to_string())
        .send()
        .await
        .map_err(|e| AppError::Io(format!("Failed to attach IAM policy: {e}")))?;

    Ok(())
}

/// Create an access key for the restricted IAM user.
async fn create_access_key(iam: &aws_sdk_iam::Client) -> Result<(String, String), AppError> {
    let result = iam
        .create_access_key()
        .user_name(IAM_USER_NAME)
        .send()
        .await
        .map_err(|e| {
            let code = e
                .as_service_error()
                .and_then(|se| se.meta().code())
                .unwrap_or_default();
            if code == "LimitExceeded" {
                AppError::Invalid(
                    "IAM user already has 2 access keys (AWS limit). \
                     Delete an existing key in the AWS console first."
                        .into(),
                )
            } else {
                AppError::Io(format!("Failed to create access key: {e}"))
            }
        })?;

    let key = result
        .access_key()
        .ok_or_else(|| AppError::Io("AWS returned no access key".into()))?;

    Ok((
        key.access_key_id().to_string(),
        key.secret_access_key().to_string(),
    ))
}

/// Split a restic `s3:` repository the way restic does: (endpoint URL, bucket, prefix).
fn parse_s3_repository(repo: &str) -> Option<(String, &str, &str)> {
    let rest = repo.strip_prefix("s3:")?;
    let (scheme, rest) = match rest.strip_prefix("http://") {
        Some(rest) => ("http", rest),
        None => {
            let https = rest.strip_prefix("https://");
            let bare = https.or_else(|| rest.strip_prefix("//"));
            ("https", bare.unwrap_or(rest))
        }
    };
    let (host, path) = rest.split_once('/')?;
    let (bucket, prefix) = path.split_once('/').unwrap_or((path, ""));
    let ok = !host.is_empty() && !bucket.is_empty();
    ok.then(|| (format!("{scheme}://{host}"), bucket, prefix))
}

/// Whether restic's container most likely can't reach this endpoint: loopback is the container itself, and
/// names that only a home network knows don't resolve with the public DNS it uses.
fn unreachable_from_container(endpoint: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(endpoint) else {
        return false; // connecting says what's wrong with it
    };
    let host = url.host_str().unwrap_or_default();
    let ip = host.trim_matches(['[', ']']).parse::<std::net::IpAddr>();
    match ip {
        Ok(ip) => ip.is_loopback(),
        Err(_) => {
            let host = host.trim_end_matches('.');
            let private = [".localhost", ".local", ".lan", ".internal", ".home.arpa"];
            !host.contains('.') || private.iter().any(|suffix| host.ends_with(suffix))
        }
    }
}

/// The region S3 names when it refuses a request signed for another one.
fn expected_region<E>(err: &SdkError<E>) -> Option<String> {
    let response = err.raw_response()?;
    if let Some(region) = response.headers().get("x-amz-bucket-region") {
        return Some(region.to_string());
    }
    let body = std::str::from_utf8(response.body().bytes()?).ok()?;
    let (_, rest) = body.split_once("<Region>")?;
    Some(rest.split_once("</Region>")?.0.to_string())
}

fn bucket_error<E: ProvideErrorMetadata>(err: &SdkError<E>, endpoint: &str) -> AppError {
    AppError::Invalid(match (err.message().or(err.code()), err.raw_response()) {
        (Some(reason), _) => format!("Couldn't open the bucket: {reason}"),
        (None, Some(r)) => format!("Couldn't open the bucket: HTTP {}", r.status().as_u16()),
        (None, None) => format!("Couldn't connect to {endpoint}"),
    })
}

/// Check that the bucket of a restic `s3:` repository can be listed with its keys. Restic can't
/// answer this: it retries wrong keys for 15 minutes.
pub async fn check_bucket(config: &BackupConfig) -> Result<(), AppError> {
    use aws_sdk_s3::config::{Credentials, Region, timeout::TimeoutConfig};

    let repo = config.repository.as_deref().unwrap_or_default();
    let (mut endpoint, bucket, prefix) = parse_s3_repository(repo).ok_or_else(|| {
        AppError::Invalid(
            "The repository needs a bucket, like s3:https://s3.amazonaws.com/mybucket".into(),
        )
    })?;
    let key = |k: &Option<String>| k.clone().filter(|k| !k.is_empty());
    let (Some(access), Some(secret)) = (key(&config.s3_access_key), key(&config.s3_secret_key))
    else {
        return Err(AppError::Invalid(
            "Enter the S3 access key and secret key".into(),
        ));
    };

    // ponytail: goes by the name; another one that just this server's DNS knows still passes here.
    if unreachable_from_container(&endpoint) {
        return Err(AppError::Invalid(format!(
            "Backups run in a container, which can't reach {endpoint}: use its LAN IP address"
        )));
    }

    let sdk_config = aws_config::defaults(aws_config::BehaviorVersion::latest())
        .no_credentials() // never use env/profile
        .credentials_provider(Credentials::new(access, secret, None, None, "myground"))
        .region(Region::new("us-east-1"))
        .timeout_config(
            TimeoutConfig::builder()
                .operation_timeout(std::time::Duration::from_secs(15))
                .build(),
        )
        .load()
        .await;
    let client = |endpoint: &str, region: String| {
        aws_sdk_s3::Client::from_conf(
            aws_sdk_s3::config::Builder::from(&sdk_config)
                .endpoint_url(endpoint)
                // Alibaba refuses path-style; restic uses the bucket's own host name there too.
                .force_path_style(!endpoint.ends_with(".aliyuncs.com"))
                .region(Region::new(region))
                .build(),
        )
    };

    // Ask for the bucket's region first, as restic does. Keys that may not ask can still list.
    let location = client(&endpoint, "us-east-1".into())
        .get_bucket_location()
        .bucket(bucket)
        .send()
        .await;
    let region = match location {
        Ok(l) => l.location_constraint().map(|c| c.as_str().to_string()),
        Err(e)
            if e.raw_response().is_none()
                || matches!(
                    e.code(),
                    Some("InvalidAccessKeyId" | "SignatureDoesNotMatch")
                ) =>
        {
            return Err(bucket_error(&e, &endpoint));
        }
        Err(e) => expected_region(&e),
    };
    let region = match region.as_deref() {
        None | Some("") => "us-east-1".to_string(),
        Some("EU") => "eu-west-1".to_string(),
        Some(r) => r.to_string(),
    };
    // The global AWS endpoint only redirects to buckets of other regions.
    if endpoint.ends_with("://s3.amazonaws.com") && region != "us-east-1" {
        endpoint = format!("https://s3.{region}.amazonaws.com");
    }

    // With the slash, since keys may be limited to `folder/*`.
    let folder = match prefix.trim_end_matches('/') {
        "" => String::new(),
        p => format!("{p}/"),
    };
    client(&endpoint, region)
        .list_objects_v2()
        .bucket(bucket)
        .prefix(folder)
        .max_keys(1)
        .send()
        .await
        .map_err(|e| bucket_error(&e, &endpoint))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_is_not_serialize() {
        // AwsSetupRequest deliberately has no Serialize derive.
        fn _assert_deserialize<T: serde::de::DeserializeOwned>() {}
        _assert_deserialize::<AwsSetupRequest>();
    }

    #[test]
    fn result_round_trips() {
        let result = AwsSetupResult {
            bucket_name: "myground-backups-abc123".into(),
            repository: "s3:https://s3.us-east-1.amazonaws.com/myground-backups-abc123".into(),
            s3_access_key: "AKIAIOSFODNN7EXAMPLE".into(),
            s3_secret_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into(),
            iam_user_name: "myground-backup".into(),
        };
        let json = serde_json::to_string(&result).unwrap();
        let parsed: AwsSetupResult = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.bucket_name, result.bucket_name);
        assert_eq!(parsed.repository, result.repository);
    }

    #[tokio::test]
    async fn empty_access_key_rejected() {
        let req = AwsSetupRequest {
            access_key: "".into(),
            secret_key: "secret".into(),
            region: "us-east-1".into(),
        };
        let err = setup_s3_backup(req).await.unwrap_err();
        assert_eq!(err.to_string(), "AWS access key is required");
    }

    #[tokio::test]
    async fn empty_secret_key_rejected() {
        let req = AwsSetupRequest {
            access_key: "AKIA1234".into(),
            secret_key: "".into(),
            region: "us-east-1".into(),
        };
        let err = setup_s3_backup(req).await.unwrap_err();
        assert_eq!(err.to_string(), "AWS secret key is required");
    }

    #[tokio::test]
    async fn empty_region_rejected() {
        let req = AwsSetupRequest {
            access_key: "AKIA1234".into(),
            secret_key: "secret".into(),
            region: "  ".into(),
        };
        let err = setup_s3_backup(req).await.unwrap_err();
        assert_eq!(err.to_string(), "AWS region is required");
    }

    #[test]
    fn repository_splits_like_restic() {
        for (repo, expected) in [
            ("s3:https://h/b", ("https://h", "b", "")),
            ("s3:http://h:9000/b/p/q", ("http://h:9000", "b", "p/q")),
            ("s3://h/b/", ("https://h", "b", "")),
            ("s3:h/b/p", ("https://h", "b", "p")),
        ] {
            let (endpoint, bucket, prefix) = parse_s3_repository(repo).unwrap();
            assert_eq!((endpoint.as_str(), bucket, prefix), expected, "{repo}");
        }
        for repo in ["s3:https://h", "s3:h/", "s3:", "/mnt/b"] {
            assert!(parse_s3_repository(repo).is_none(), "{repo}");
        }
    }

    #[test]
    fn endpoints_the_container_cannot_reach() {
        for e in [
            "http://localhost:9000",
            "http://127.0.0.1",
            "http://[::1]:9000",
            "http://nas:9000",
            "http://NAS.local:9000",
        ] {
            assert!(unreachable_from_container(e), "{e}");
        }
        for e in [
            "http://192.168.1.2:9000",
            "http://192.168.1.2:90000", // not a port
            "https://s3.amazonaws.com",
        ] {
            assert!(!unreachable_from_container(e), "{e}");
        }
    }

    /// An S3 server with one bucket `b` in region `eu-test-1`, for the access key `AK`, which may only list `backups/`.
    async fn fake_s3() -> String {
        use axum::http::{HeaderMap, StatusCode, Uri};

        async fn answer(uri: Uri, headers: HeaderMap) -> (StatusCode, String) {
            let auth = headers["authorization"].to_str().unwrap();
            let error = |status, code: &str, extra: &str| {
                let body = format!(
                    "<Error><Code>{code}</Code><Message>{code} message</Message>{extra}</Error>"
                );
                (status, body)
            };
            if !auth.contains("Credential=AK/") {
                return error(StatusCode::FORBIDDEN, "InvalidAccessKeyId", "");
            }
            if !auth.contains("/eu-test-1/s3/") {
                let region = "<Region>eu-test-1</Region>";
                let code = "AuthorizationHeaderMalformed";
                return error(StatusCode::BAD_REQUEST, code, region);
            }
            if uri.path().trim_end_matches('/') != "/b" {
                return error(StatusCode::NOT_FOUND, "NoSuchBucket", "");
            }
            let query = uri.query().unwrap_or_default();
            if query.contains("list-type=2") && !query.contains("prefix=backups%2F") {
                return error(StatusCode::FORBIDDEN, "AccessDenied", "");
            }
            let body = "<ListBucketResult><Name>b</Name></ListBucketResult>";
            (StatusCode::OK, body.into())
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, axum::Router::new().fallback(answer))
                .await
                .unwrap()
        });
        // Reaches this machine without being a loopback address, which the check refuses.
        format!("s3:http://0.0.0.0:{}", addr.port())
    }

    #[tokio::test]
    async fn destination_without_password_tests_the_bucket() {
        let s3 = fake_s3().await;
        let verify = async |repo: String, access: &str, secret: Option<&str>| {
            crate::backup::verify_destination(&BackupConfig {
                repository: Some(repo),
                s3_access_key: Some(access.into()),
                s3_secret_key: secret.map(Into::into),
                ..Default::default()
            })
            .await
        };

        let ok = verify(format!("{s3}/b/backups"), "AK", Some("SK")).await;
        assert!(ok.ok, "{:?}", ok.error);
        assert_eq!(ok.snapshot_count, None);
        assert!(ok.message.unwrap().starts_with("Bucket reached"));

        for (bucket, access, secret, expected) in [
            ("b/other", "AK", Some("SK"), "AccessDenied message"),
            ("b", "WRONG", Some("SK"), "InvalidAccessKeyId message"),
            ("missing", "AK", Some("SK"), "NoSuchBucket message"),
            ("b", "AK", None, "Enter the S3 access key and secret key"),
        ] {
            let failed = verify(format!("{s3}/{bucket}"), access, secret).await;
            assert!(!failed.ok);
            let error = failed.error.unwrap();
            assert!(error.contains(expected), "{error}");
        }
    }

    /// Needs Docker, and takes a minute. In restic's container 0.0.0.0 is the container itself, so it keeps retrying.
    #[tokio::test]
    #[ignore]
    async fn verify_gives_up_on_a_restic_that_keeps_retrying() {
        let result = crate::backup::verify_repo(&BackupConfig {
            repository: Some(format!("{}/b/backups", fake_s3().await)),
            password: Some("pw".into()),
            s3_access_key: Some("AK".into()),
            s3_secret_key: Some("SK".into()),
            ..Default::default()
        })
        .await;
        let error = result.error.unwrap();
        assert!(error.ends_with("within a minute"), "{error}");
    }
}
