#!/bin/bash
# Renders the README's video loops (assets/readme/video-en.webp, video-ru.webp): seven seconds of the launch film
# (Drop, Check, Pick, Convert) with the "Watch the video" button from art.html, rounded corners, a crossfade at the seam.
#   bash video.sh <aep-downgrader-2.0-made-here.mp4>
# Needs Chromium, ImageMagick, ffmpeg and Python with Pillow. Every frame is a key frame: partial frames drift in
# brightness on the film's dark grain and show up as rectangles, and they barely save space on grain anyway.
# Frames go to /var/tmp (about 350 MB): on many systems /tmp lives in RAM.
set -euo pipefail
film=$(realpath "$1"); cd "$(dirname "$0")"
tmp=$(mktemp -d -p /var/tmp); trap 'rm -rf "$tmp"' EXIT
S=15.4 D=7.0 X=0.4 W=1140 H=642 R=27 FPS=25
magick -size ${W}x$H xc:black -fill white -draw "roundrectangle 0,0 $((W-1)),$((H-1)) $R,$R" "$tmp/mask.png"
for lang in en ru; do
  chromium --headless=new --disable-gpu --hide-scrollbars --default-background-color=00000000 --window-size=520,110 \
    --force-device-scale-factor=2 --virtual-time-budget=1500 --screenshot="$tmp/btn.png" "file://$PWD/art.html#watch-$lang" >/dev/null 2>&1
  magick "$tmp/btn.png" -trim +repage "$tmp/btn.png"
  mkdir "$tmp/$lang"
  # The loop opens on the last 0.4 s fading into the first, so its end runs straight into its start.
  ffmpeg -v error -ss $S -t 7.5 -i "$film" -i "$tmp/btn.png" -loop 1 -i "$tmp/mask.png" -filter_complex \
    "[0:v]fps=$FPS,scale=$W:$H,split[a][b];[a]trim=start=$D:duration=$X,setpts=PTS-STARTPTS[tail];[b]trim=0:$D,setpts=PTS-STARTPTS[head];
     [tail][head]xfade=transition=fade:duration=$X:offset=0[loop];[1:v]scale=iw*0.75:-1[btn];
     [loop][btn]overlay=(W-w)/2:H-h-24,format=rgba[v];[2:v]format=gray[m];[v][m]alphamerge" -t $D "$tmp/$lang/%04d.png"
  python3 - "$tmp/$lang" "video-$lang.webp" $FPS <<'PY'
import glob, sys
from PIL import Image
frames = [Image.open(f) for f in sorted(glob.glob(sys.argv[1] + "/*.png"))]
frames[0].save(sys.argv[2], "WEBP", save_all=True, append_images=frames[1:], duration=1000 // int(sys.argv[3]), loop=0,
               quality=75, method=6, kmin=0, kmax=1, allow_mixed=False)
PY
done
ls -l video-en.webp video-ru.webp
