#!/usr/bin/env bash
# Example script tool: each declared param arrives as an env var, and the
# full JSON input is on stdin.
echo "Hello, ${name:-world}!"
