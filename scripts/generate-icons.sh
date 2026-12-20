#!/usr/bin/env bash
# Generate PNG/ICO icons + og-image.png from the SVG sources in frontend/public.
# Needs: rsvg-convert (librsvg) and ImageMagick (convert) for the .ico.
set -euo pipefail
cd "$(dirname "$0")/../frontend/public"

rsvg-convert -w 16 -h 16 favicon.svg -o favicon-16x16.png
rsvg-convert -w 32 -h 32 favicon.svg -o favicon-32x32.png
rsvg-convert -w 48 -h 48 favicon.svg -o favicon-48x48.png
convert favicon-16x16.png favicon-32x32.png favicon-48x48.png favicon.ico
rm -f favicon-48x48.png
rsvg-convert -w 180 -h 180 favicon.svg -o apple-touch-icon.png
rsvg-convert -w 192 -h 192 favicon.svg -o icon-192.png
rsvg-convert -w 512 -h 512 favicon.svg -o icon-512.png
rsvg-convert -w 512 -h 512 favicon.svg -o icon-maskable-512.png
rsvg-convert -w 1200 -h 630 og-image.svg -o og-image.png
echo "icons generated in frontend/public"
