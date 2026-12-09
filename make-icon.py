"""Regenerate the application icon and its preview (requires Pillow)."""
from pathlib import Path

from PIL import Image, ImageDraw

HERE = Path(__file__).resolve().parent
SCALE = 128
SIZES = (16, 20, 24, 32, 40, 48, 64, 128, 256)


def box(values):
    return tuple(round(n * SCALE) for n in values)


def main():
    canvas = Image.new("RGBA", (16 * SCALE, 16 * SCALE))
    draw = ImageDraw.Draw(canvas)
    jade, ivory, mint = "#175A4D", "#F6FFF9", "#A1EBD6"
    draw.rounded_rectangle(box((0.75, 0.75, 15.25, 15.25)), 3.5 * SCALE, fill=jade)

    # A heavy check and two lines read as a checklist even at 16 pixels.
    points = ((3.1, 6.1), (4.45, 7.4), (6.8, 4.7))
    stroke = 1.4
    draw.line([box(point) for point in points], fill=ivory, width=round(stroke * SCALE))
    for x, y in points:
        r = stroke / 2
        draw.ellipse(box((x - r, y - r, x + r, y + r)), fill=ivory)
    draw.rounded_rectangle(box((8.25, 5.26, 13.05, 6.87)), 0.8 * SCALE, fill=ivory)
    draw.ellipse(box((3.71, 9.88, 5.43, 11.60)), fill=mint)
    draw.rounded_rectangle(box((8.25, 9.92, 13.05, 11.54)), 0.8 * SCALE, fill=mint)

    preview = canvas.resize((256, 256), Image.Resampling.LANCZOS)
    preview.save(HERE / "todo-board-icon.png")
    preview.save(HERE / "todo-board.ico", sizes=[(n, n) for n in SIZES])


if __name__ == "__main__":
    main()
