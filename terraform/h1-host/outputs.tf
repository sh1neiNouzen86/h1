output "instance_id" {
  description = "EC2 instance ID of the h1 host"
  value       = aws_instance.h1_host.id
}

output "instance_public_ip" {
  description = "Public IP of the h1 host (if assigned)"
  value       = aws_instance.h1_host.public_ip
}

output "instance_private_ip" {
  description = "Private IP of the h1 host"
  value       = aws_instance.h1_host.private_ip
}

output "ssm_session_command" {
  description = "Command to start an SSM session to the h1 host"
  value       = "aws ssm start-session --target ${aws_instance.h1_host.id}"
}