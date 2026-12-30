---
name: securing-s3-buckets
description: Static review rules for AWS S3 bucket security, encryption, bucket policies, access logging, CloudTrail data events, and GuardDuty checks. Not for self-hosted RustFS, MinIO, GCS, or S3 Tables.
---

# AWS S3 Bucket Security Review Rules

Scope: apply these rules to AWS S3 buckets only. Do not apply to self-hosted RustFS, MinIO, GCS, or S3 Tables.

- Flag weakening Block Public Access defaults (`BlockPublicAcls`, `IgnorePublicAcls`, `BlockPublicPolicy`, `RestrictPublicBuckets` must remain `true`) or disabling `BucketOwnerEnforced` object ownership.
- Flag bucket creation calls outside `us-east-1` that omit `LocationConstraint=<region>`. Note the account-regional namespace pattern (`<prefix>-<account-id>-<region>-an`) when applicable.
- Expect bucket versioning `Enabled` on buckets storing important or regulated data.
- For SSE-S3 encryption, require `AES256` and `BlockedEncryptionTypes: {"EncryptionType": ["SSE-C"]}` to block SSE-C.
- For SSE-KMS encryption (`aws:kms`), require `BucketKeyEnabled: true` (note `BucketKeyEnabled` is unsupported on `aws:kms:dsse`) and a customer-managed key specified by full ARN (`arn:aws:kms:<region>:<account>:key/<key-id>`). Flag `aws/s3` or KMS key aliases because the AWS API accepts both silently.
- Scope KMS key policies for S3 (`kms:Encrypt`, `kms:Decrypt`, `kms:ReEncrypt*`, `kms:GenerateDataKey*`, `kms:DescribeKey`) with `StringEquals` conditions for `kms:ViaService: s3.<region>.amazonaws.com` and `kms:CallerAccount: <account-id>`.
- Flag scripts or automation calling `put-bucket-policy` without first fetching and merging existing policy statements (handling `NoSuchBucketPolicy`), because `put-bucket-policy` replaces the entire policy document.
- Require an HTTPS-only `Deny` statement on `s3:*` covering both `arn:aws:s3:::<bucket>/*` and `arn:aws:s3:::<bucket>` with `Condition: {"Bool": {"aws:SecureTransport": "false"}}`.
- On server access logging target buckets, scope `logging.s3.amazonaws.com` `s3:PutObject` with `StringEquals: {"aws:SourceAccount": "<account-id>"}` and `ArnLike: {"aws:SourceArn": "arn:aws:s3:::<bucket>"}`.
- Flag CloudTrail `get-event-selectors` or `put-event-selectors` calls targeting the bucket region instead of `--region <trail-home-region>`. Data event resources use `AWS::S3::Object` with `arn:aws:s3:::<bucket>/` (trailing slash, no `*` wildcard; also for advanced event selector `StartsWith` prefixes). Use `arn:aws:s3` to log all objects across all buckets in the account.
- Flag scripts calling GuardDuty `create-detector --enable` unconditionally (fails with `BadRequestException` if a detector exists). Require checking `list-detectors` first and verifying `S3_DATA_EVENTS` is `ENABLED`.
- Handle `ObjectLockConfigurationNotFoundError` as Object Lock disabled, not as an unexpected failure.
- Check core AWS Config compliance rules where applicable: `s3-bucket-public-read-prohibited`, `s3-bucket-ssl-requests-only`, `s3-bucket-versioning-enabled`, and `s3-bucket-logging-enabled`.
