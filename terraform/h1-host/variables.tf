variable "instance_type" {
  description = "arm64 instance type for the h1 host"
  type        = string
  default     = "t4g.medium"
}

variable "subnet_id" {
  description = "Subnet for the instance; it needs outbound internet"
  type        = string
}

variable "disk_gb" {
  description = "Root volume size; the toolchains and the build need several GB"
  type        = number
  default     = 30
}

variable "git_ref" {
  description = "Branch, tag or commit of h1 to build"
  type        = string
  default     = "main"

  validation {
    condition     = can(regex("^[A-Za-z0-9][A-Za-z0-9._/-]*$", var.git_ref))
    error_message = "git_ref may use letters, digits, and . _ / - only."
  }
}

variable "h1_user" {
  description = "Existing non-root user that builds h1"
  type        = string
  default     = "ec2-user"

  validation {
    condition     = can(regex("^[a-z_][a-z0-9_-]*$", var.h1_user)) && var.h1_user != "root"
    error_message = "h1_user must be a plain user name other than root."
  }
}
