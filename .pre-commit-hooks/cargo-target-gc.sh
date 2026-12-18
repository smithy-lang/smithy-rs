#!/bin/bash
#
# Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
# SPDX-License-Identifier: Apache-2.0
#

set -e
# Opt in with: git config --global smithy-rs.cargoTargetGc true
[ "$(git config --type=bool --get smithy-rs.cargoTargetGc)" = true ] || exit 0
cd "$(git rev-parse --show-toplevel)" && ./tools/cargo-target-gc/cargo-target-gc --hook --worktrees
