terraform {
  required_version = ">= 1.5"
  required_providers {
    aws = {
      source  = "hashicorp/aws"
      version = ">= 5.0, < 7.0"
    }
  }
}

data "aws_ssm_parameter" "amazon_linux_2023_ami" {
  name = "/aws/service/ami-amazon-linux-latest/al2023-ami-kernel-default-arm64"
}

# The security group must be in the subnet's own VPC.
data "aws_subnet" "h1_host" {
  id = var.subnet_id
}

resource "aws_iam_role" "h1_host" {
  name_prefix = "h1-host-"

  assume_role_policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Action = "sts:AssumeRole"
      Effect = "Allow"
      Principal = {
        Service = "ec2.amazonaws.com"
      }
    }]
  })
}

resource "aws_iam_role_policy_attachment" "ssm_core" {
  role       = aws_iam_role.h1_host.name
  policy_arn = "arn:aws:iam::aws:policy/AmazonSSMManagedInstanceCore"
}

resource "aws_iam_instance_profile" "h1_host" {
  name_prefix = "h1-host-"
  role        = aws_iam_role.h1_host.name
}

resource "aws_security_group" "h1_host" {
  name_prefix = "h1-host-"
  description = "h1 host: nothing inbound"
  vpc_id      = data.aws_subnet.h1_host.vpc_id

  egress {
    from_port   = 0
    to_port     = 0
    protocol    = "-1"
    cidr_blocks = ["0.0.0.0/0"]
  }

  tags = {
    Name = "h1-host"
  }
}

resource "aws_instance" "h1_host" {
  ami                    = data.aws_ssm_parameter.amazon_linux_2023_ami.value
  instance_type          = var.instance_type
  iam_instance_profile   = aws_iam_instance_profile.h1_host.name
  vpc_security_group_ids = [aws_security_group.h1_host.id]
  subnet_id              = var.subnet_id

  root_block_device {
    volume_type = "gp3"
    volume_size = var.disk_gb
    encrypted   = true
  }

  metadata_options {
    http_tokens = "required"
  }

  user_data = templatefile("${path.module}/user-data.sh.tftpl", {
    git_ref = var.git_ref
    h1_user = var.h1_user
  })
  user_data_replace_on_change = true

  # A newer image alone must not replace the host.
  lifecycle {
    ignore_changes = [ami]
  }

  tags = {
    Name = "h1-host"
  }
}
