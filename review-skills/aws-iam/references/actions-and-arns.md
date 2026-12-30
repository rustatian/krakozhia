# Invalid AWS IAM Actions and ARN Rules

## Invalid or Non-Existent IAM Actions

| Invalid action in policy | Valid replacement |
| --- | --- |
| `s3:UploadPartCopy` | `s3:PutObject` (dest) and `s3:GetObject` (src) |
| `s3:CopyObject` | `s3:PutObject` (dest) and `s3:GetObject` (src) |
| `s3:SelectObjectContent` | `s3:GetObject` |
| `s3:HeadObject` | `s3:GetObject` |
| `s3:HeadBucket` | `s3:ListBucket` |
| `s3:ListBuckets` | `s3:ListAllMyBuckets` |
| `s3:ListObjectVersions` | `s3:ListBucketVersions` |
| `s3:DeleteBucketEncryption` | `s3:PutEncryptionConfiguration` |
| `s3:GetObjectLockConfiguration` | `s3:GetBucketObjectLockConfiguration` |
| `s3:CreateMultipartUpload` | `s3:PutObject` |
| `dynamodb:BatchExecuteStatement` | `dynamodb:PartiQLDelete`, `dynamodb:PartiQLInsert`, `dynamodb:PartiQLSelect`, `dynamodb:PartiQLUpdate` |
| `apigateway:CreateRestApi` | `apigateway:POST` and `apigateway:PUT` on `arn:aws:apigateway:*::/restapis` |
| `apigateway:CreateApi` / `apigatewayv2:CreateApi` | `apigateway:POST` on `arn:aws:apigateway:*::/apis` |
| `apigateway:UpdateStage` | `apigateway:PATCH` on `arn:aws:apigateway:*::/restapis/*/stages/*` |
| `apigateway:DeleteRestApi` | `apigateway:DELETE` on `arn:aws:apigateway:*::/restapis/<api-id>` |

## API Gateway ARNs

- Both REST APIs (`/restapis`) and HTTP APIs (`/apis`) use the `apigateway:` IAM action prefix.
- Flag `/v2/apis` in IAM resource ARNs and flag `"Resource": "*"`.
- Data-plane invocation uses `execute-api:Invoke` on `arn:aws:execute-api:*:*:<api-id>/<stage>/*/*`.

## Lambda Creation Cross-Service Requirements

- `lambda:CreateFunction` also requires `lambda:GetLayerVersion` when attaching layers, `lambda:TagResource` when tagging at creation, and `iam:PassRole` constrained with `iam:PassedToService: lambda.amazonaws.com` in a separate statement.
