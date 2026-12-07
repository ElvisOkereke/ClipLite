# Third-party notices

ClipLite is MIT-licensed; see `LICENSE`. It bundles the following third-party software.

## FFmpeg (ffmpeg.exe, ffprobe.exe)

- **Version:** 8.1.1, the gyan.dev "essentials" Windows build. It is unmodified and is verified by SHA-256 at build time (`scripts/fetch-ffmpeg.ps1`).
- **License:** GNU General Public License, version 3 (the build is configured with `--enable-gpl --enable-version3`). The full license text is in `bin/FFmpeg-LICENSE.txt`. The build's own README is in `bin/FFmpeg-README.txt` and lists the included libraries and their versions.
- **How ClipLite uses it:** ClipLite runs FFmpeg as a separate program. It does not link to it.
- **Source code:**
  - FFmpeg source for this version: https://ffmpeg.org/releases/ffmpeg-8.1.1.tar.xz (also tagged `n8.1.1` at https://github.com/FFmpeg/FFmpeg).
  - The Windows build, with its build information: https://github.com/GyanD/codexffmpeg/releases/tag/8.1.1 and https://www.gyan.dev/ffmpeg/builds/.
  - If these links ever stop working, open an issue at https://github.com/ElvisOkereke/ClipLite and we will provide the corresponding source.

FFmpeg is a trademark of Fabrice Bellard, originator of the FFmpeg project.
