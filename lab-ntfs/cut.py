"""cut.py IMG TRACE free|torn: replay the writes on the original image and stop there."""
import os, pickle, sys
img, trace, mode = sys.argv[1:]
fd = os.open(img, os.O_RDWR | getattr(os, "O_BINARY", 0)); n = 0
for what, off, data in pickle.load(open(trace, "rb")):
    if what == "commit":
        n += 1
        if n == 5 and mode == "torn": data = data[:512]
    os.lseek(fd, off, 0); os.write(fd, data)
    if what == "commit" and n == 5: break
os.close(fd)
