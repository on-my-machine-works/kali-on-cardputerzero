#define main splash_main
#include "../cz-splash.c"
#undef main
#include <assert.h>

int main(void)
{
    struct fb_fix_screeninfo fix = { .line_length = 640 };
    struct fb_var_screeninfo var = { .bits_per_pixel = 16 };
    const size_t len = 640 * 170;

    assert(fits(&fix, &var, len, 320, 170));
    assert(!fits(&fix, &var, len - 1, 320, 170));
    var.yoffset = 1;
    assert(!fits(&fix, &var, len, 320, 170) && fits(&fix, &var, 2 * len, 320, 170));
    var.yoffset = UINT32_MAX;
    assert(!fits(&fix, &var, len, 320, 170));
    var.yoffset = 0;
    var.xoffset = UINT32_MAX;
    assert(!fits(&fix, &var, len, 320, 170));
    var.xoffset = 0;
    var.bits_per_pixel = 32;
    assert(!fits(&fix, &var, len, 320, 170) && fits(&fix, &var, len, 160, 170));
    fix.line_length = 1282;
    assert(!fits(&fix, &var, 1282 * 170, 320, 170));
    puts("[OK] boot splash bounds");
    return 0;
}
