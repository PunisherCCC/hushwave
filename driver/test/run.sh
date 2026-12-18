#!/bin/sh
# Builds and runs the user-mode test of the driver's ring consumer.
set -e
cd "$(dirname "$0")"
${CXX:-g++} -std=c++17 -O1 -Wall -Wno-unknown-pragmas -Ifake -I../Source/Utilities test_hushring.cpp -o test_hushring
./test_hushring
