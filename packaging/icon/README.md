# utter's icon

`../AppIcon.icns` is drawn by `draw.py` (needs Pillow): a lowercase "u" whose bowl holds
a rising sound wave, white on a blue-to-teal gradient. To make it again:

```sh
python3 packaging/icon/draw.py /tmp/AppIcon.iconset
iconutil -c icns /tmp/AppIcon.iconset -o packaging/AppIcon.icns
```

Nothing runs this at build time; the `.icns` file is committed.
