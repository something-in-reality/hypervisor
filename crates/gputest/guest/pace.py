# pace.py <rate>: writes the bytes of each line of hexadecimal digits it reads, <rate> lines a second.
import sys
import time

due = time.monotonic()
for line in sys.stdin:
    sys.stdout.buffer.write(bytes.fromhex(line))
    sys.stdout.buffer.flush()
    due += 1 / float(sys.argv[1])
    time.sleep(max(0, due - time.monotonic()))
