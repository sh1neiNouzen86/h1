# H1 host on AWS

One private arm64 machine that builds h1 on first boot. **Applying it creates
paid resources** (an EC2 instance and its disk) that bill until destroyed. See
[EC2](https://aws.amazon.com/ec2/pricing/) and
[EBS](https://aws.amazon.com/ebs/pricing/) pricing.

It creates a `t4g.medium` Amazon Linux 2023 instance with an encrypted 30 GB
gp3 root volume, IMDSv2 required, a security group with no inbound rule, and a
role holding only `AmazonSSMManagedInstanceCore`. There is no SSH key, and no
secret goes into user data or state.

The first boot installs git and a C compiler, fetches rustup 1.29.4 (Rust
1.92.0) and Zig 0.15.2 and checks their checksums, builds h1 as `h1_user` and
puts it in `/usr/local/bin`. The log is `/var/log/cloud-init-output.log`.

## Use

    export AWS_REGION=...
    terraform init
    terraform apply -var subnet_id=subnet-... -var git_ref=rebuild
    aws ssm start-session --target <instance_id>    # then: sudo su - ec2-user
    terraform destroy -var subnet_id=subnet-...

Until `rebuild` is merged, `main` is the old h1: pass `git_ref=rebuild`. The
subnet needs outbound internet. CI only formats, validates and renders this
module; nothing is applied.
