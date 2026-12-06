#!/bin/sh
# Exit 0 only when greet.sh prints the expected greeting.
[ "$(sh greet.sh)" = "hello, world" ]
