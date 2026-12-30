---
name: aws-iam
description: Static review rules for AWS IAM policies, trust policies, condition operators, privilege escalation paths, STS, Organizations, and invalid IAM actions. Not for GCP IAM or application RBAC.
---

# AWS IAM Review Rules

Scope: apply these rules to AWS IAM policies, trust policies, SDK calls, and AWS Terraform resources only. Do not apply to GCP IAM, Kubernetes RBAC, or application RBAC.

Read `references/actions-and-arns.md` when reviewing IAM action names, API Gateway ARNs, or Lambda creation policies.

## Policy Evaluation and Condition Traps

- `ForAllValues` evaluates to `true` when the context key is absent or empty. In `Allow` statements using `ForAllValues`, require a companion `Null: { "<same-key>": "false" }` condition on the same key.
- `ForAnyValue` evaluates to `false` when the context key is absent. In `Deny` statements using `ForAnyValue:StringNotLike` (or similar negative checks), require a companion `Deny` statement with `Null: { "<key>": "true" }`.
- `aws:TagKeys` is case-sensitive (unlike `aws:PrincipalTag/<k>`, `aws:ResourceTag/<k>`, and `aws:RequestTag/<k>`). In a `Deny` protecting tag keys, flag `ForAnyValue:StringEquals` (bypassed by re-cased keys) and require `ForAnyValue:StringEqualsIgnoreCase` with exact key names. Do not use wildcards (`StringLike` has no `IgnoreCase` variant) and do not add a companion `Null: "true"` `Deny` (blocks untagged requests).
- Flag `ForAnyValue` or `ForAllValues` applied to scalar condition keys (`String`, `Bool`, `ARN`, `Numeric`, such as `dynamodb:EnclosingOperation` or `dynamodb:FullTableScan`). Use set operators only on array keys (`ArrayOfString`, `ArrayOfARN`, `ArrayOfNumeric`, such as `aws:TagKeys`, `dynamodb:Attributes`, `dynamodb:LeadingKeys`).
- Note that resource-based policies granting access to an IAM user ARN bypass permissions boundaries within the same account.

## Privilege Escalation and Scoping

- Flag `"Action": "*"` paired with `"Resource": "*"`, and flag `"Resource": "*"` for resource-scoped object or table actions (such as S3 objects or DynamoDB tables).
- Flag direct IAM policy manipulation actions in non-admin roles: `iam:PutGroupPolicy`, `iam:PutRolePolicy`, `iam:PutUserPolicy`, `iam:CreatePolicy`, `iam:CreatePolicyVersion`, `iam:AttachGroupPolicy`, `iam:AttachRolePolicy`, and `iam:AttachUserPolicy`.
- Flag `iam:PassRole` with `"Resource": "*"` combined with compute create or update actions (EC2 `RunInstances`, Lambda `CreateFunction`/`UpdateFunctionConfiguration`, ECS `RegisterTaskDefinition`, Glue, SageMaker, CloudFormation). Require scoping `Resource` to specific role ARNs or an IAM path plus `iam:PassedToService`.
- Scope CloudWatch Logs actions (`logs:CreateLogStream`, `logs:PutLogEvents`, `logs:DescribeLogStreams`) to `arn:aws:logs:<region>:<account>:log-group:<name>:*`.
- Split permission statements by purpose (for example source read vs target write) and use distinct roles per hop in multi-service chains.

## Trust Policies and Role Management

- Keep trust policies (`AssumeRolePolicyDocument`) separate from permission policies.
- Flag service trust policies missing confused-deputy conditions (`aws:SourceAccount` and `aws:SourceArn`) for services that populate them (Glue, CloudTrail, Firehose, Lambda, S3 replication, DataSync, VPC Flow Logs).
- Verify the trust policy service principal matches the runtime caller invoking `sts:AssumeRole` (for example Synthetics canaries use `lambda.amazonaws.com`).
- For Redshift Serverless trust policies, require both `redshift-serverless.amazonaws.com` and `redshift.amazonaws.com`.
- Check whether an AWS service-linked role already exists (for example GuardDuty or Auto Scaling) before creating a custom role.
- Check existing ownership tags (`aws:cloudformation:stack-name`, `managed-by: terraform`) before modifying externally managed roles.
- Note that IAM OIDC providers no longer require hardcoded thumbprints for most providers verified by trusted CAs.

## STS, Organizations, CloudTrail, MFA, SAML, and SDK Traps

- STS `GetSessionToken` forbids IAM APIs unless MFA is present and forbids all STS APIs except `AssumeRole` and `GetCallerIdentity`.
- Cross-account `AssumeRole` into an opt-in region requires the target account to enable that region.
- Role chaining enforces a 1-hour maximum session duration.
- AWS Organizations: suspended or closed accounts cannot be removed until permanently closed (~90 days); remove first, then close.
- Organizations policy delegation uses `PutResourcePolicy`, not `register-delegated-administrator`. AI opt-out policies require the management account by default.
- Organizations exception name trap: `DuplicatePolicyAttachmentException`, not `PolicyAlreadyAttachedException`.
- CloudTrail logs `AcceptHandshake` and `DeclineHandshake` in the acting account only (not the management account unless an Organization trail exists). `ConsoleLogin` region varies by endpoint and cookies.
- Boto3 IAM `AccessKey` exposes `activate()`, `deactivate()`, and `delete()`, not `update()`.
- IAM instance profiles can hit eventual-consistency races immediately after waiter completion.
- Managed policies allow at most 5 versions.
- MFA resync-only `NotAction` policies must list `iam:ListMFADevices`, `iam:ListVirtualMFADevices`, and `iam:ResyncMFADevice` exactly.
- SAML encrypted assertion ACS URL format is `https://region-code.signin.aws.amazon.com/saml/acs/IdP-ID` with the IdP private key uploaded in `.pem` format.
- Flag logging, committing, or leaving uncleaned `terraform show -json` plan files because they may contain secrets.
