// Generate Yambaru Labels from DejaVu Sans Mono, not a runtime font lookup.
#include <ft2build.h>
#include FT_FREETYPE_H
#include FT_SFNT_NAMES_H
#include FT_TRUETYPE_IDS_H
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

enum { columns = 64, capacity = 4096 };

static void fail(const char *message) {
    fprintf(stderr, "label-atlas: %s\n", message);
    exit(EXIT_FAILURE);
}

// The English Macintosh license in this face is ASCII, including the full
// original copyright, permission and trademark notices. Keep it in the asset.
static void notice(FT_Face face) {
    for (FT_UInt i = 0; i < FT_Get_Sfnt_Name_Count(face); ++i) {
        FT_SfntName name;
        if (!FT_Get_Sfnt_Name(face, i, &name) &&
            name.platform_id == TT_PLATFORM_MACINTOSH &&
            name.language_id == TT_MAC_LANGID_ENGLISH &&
            name.name_id == TT_NAME_ID_LICENSE && name.string_len) {
            fwrite(name.string, 1, name.string_len, stdout);
            putchar(0);
            return;
        }
    }
    fail("missing embedded license");
}

struct sheet {
    FT_Face face;
    int baseline, width, height;
    unsigned char *pixels;
};

static struct sheet sheet(FT_Library library, const char *path, int size, int width, int height) {
    FT_Face face;
    if (FT_New_Face(library, path, 0, &face) || !face->family_name ||
        strcmp(face->family_name, "DejaVu Sans Mono") || !face->style_name ||
        strcmp(face->style_name, "Book") || FT_Select_Charmap(face, FT_ENCODING_UNICODE) ||
        FT_Set_Pixel_Sizes(face, 0, size))
        fail("expected DejaVuSansMono.ttf");
    unsigned char *pixels = calloc(capacity, width * height / 2);
    if (!pixels)
        fail("cannot allocate masks");
    return (struct sheet){face, size, width, height, pixels};
}

static bool draw(struct sheet s, FT_UInt index, int slot) {
    if (FT_Load_Glyph(s.face, index, FT_LOAD_RENDER | FT_LOAD_NO_BITMAP))
        fail("cannot render glyph");
    FT_GlyphSlot glyph = s.face->glyph;
    FT_Bitmap *bitmap = &glyph->bitmap;
    if (bitmap->pixel_mode != FT_PIXEL_MODE_GRAY || bitmap->num_grays != 256)
        fail("expected grayscale coverage");
    bool ink = false;
    for (int y = 0; y < s.height; ++y) {
        int offset = (slot / columns * s.height + y) * columns + slot % columns;
        unsigned char *row = s.pixels + offset * s.width / 2;
        memset(row, 0, s.width / 2);
        unsigned sy = y - s.baseline + glyph->bitmap_top;
        if (sy >= bitmap->rows)
            continue;
        for (int x = 0; x < s.width; ++x) {
            unsigned sx = x - glyph->bitmap_left;
            if (sx >= bitmap->width)
                continue;
            // Pixman A4 on little-endian Linux: even pixel in low nibble.
            unsigned alpha = bitmap->buffer[(int)sy * bitmap->pitch + sx];
            unsigned coverage = (alpha + 8) / 17;
            row[x / 2] |= coverage << (4 * (x % 2));
            ink |= coverage != 0;
        }
    }
    return ink;
}

static void finish(struct sheet s, int count) {
    int rows = (count + columns - 1) / columns;
    fwrite(s.pixels, columns * s.width * s.height / 2, rows, stdout);
    free(s.pixels);
    FT_Done_Face(s.face);
}

int main(int argc, char **argv) {
    FT_Library library;
    if (argc != 2 || FT_Init_FreeType(&library))
        fail("usage: label-atlas DejaVuSansMono.ttf");
    struct sheet small = sheet(library, argv[1], 13, 8, 18);
    struct sheet large = sheet(library, argv[1], 20, 12, 27);
    FT_Face face = small.face;
    printf("Yambaru Labels 1\n");
    FT_UInt index;
    int count = 0;
    for (FT_ULong c = FT_Get_First_Char(face, &index); index; c = FT_Get_Next_Char(face, c, &index)) {
        if (c < 32 || (c >= 127 && c < 160))
            continue;
        if (count == capacity)
            fail("too many glyphs");
        // A scalar with no ink at either size must use its visible escape.
        if (c == ' ' || (draw(small, index, count) && draw(large, index, count))) {
            printf("%lx ", c);
            ++count;
        }
    }
    putchar('\n');
    notice(face);
    finish(small, count);
    finish(large, count);
    FT_Done_FreeType(library);
    if (fflush(stdout) || ferror(stdout))
        fail("cannot write atlas");
    return EXIT_SUCCESS;
}
