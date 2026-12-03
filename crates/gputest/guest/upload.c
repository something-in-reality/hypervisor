// upload: texture uploads with pixel-store parameters (row length, skipped pixels and rows,
// alignment; from memory and from a pixel buffer; whole and sub-rectangles), read back and
// compared, on surfaceless EGL. Widths 61 and 3600 have rows whose bytes are not a multiple of
// 16 and of 256. Before them it prints the driver's versions of OpenGL ES and of desktop OpenGL's
// core profile.
#include <EGL/egl.h>
#include <EGL/eglext.h>
#include <GLES3/gl3.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static unsigned char px(int x, int y, int c) { return (unsigned char)((x * 7 + y * 13 + c * 61) & 0xff); }

int main(void) {
  EGLDisplay d = eglGetPlatformDisplay(EGL_PLATFORM_SURFACELESS_MESA, EGL_DEFAULT_DISPLAY, NULL);
  if (!eglInitialize(d, NULL, NULL)) { puts("no EGL"); return 2; }
  eglBindAPI(EGL_OPENGL_ES_API);
  EGLConfig cfg; EGLint n;
  eglChooseConfig(d, (EGLint[]){EGL_SURFACE_TYPE, EGL_PBUFFER_BIT, EGL_RENDERABLE_TYPE, EGL_OPENGL_ES3_BIT, EGL_NONE}, &cfg, 1, &n);
  EGLContext ctx = eglCreateContext(d, cfg, EGL_NO_CONTEXT, (EGLint[]){EGL_CONTEXT_MAJOR_VERSION, 3, EGL_NONE});
  eglMakeCurrent(d, EGL_NO_SURFACE, EGL_NO_SURFACE, ctx);
  printf("renderer: %s\n", glGetString(GL_RENDERER));
  printf("versions: %s", glGetString(GL_VERSION));
  eglBindAPI(EGL_OPENGL_API);
  EGLContext core = eglCreateContext(d, EGL_NO_CONFIG_KHR, EGL_NO_CONTEXT, (EGLint[]){EGL_CONTEXT_MAJOR_VERSION, 3, EGL_CONTEXT_MINOR_VERSION, 2, EGL_CONTEXT_OPENGL_PROFILE_MASK, EGL_CONTEXT_OPENGL_CORE_PROFILE_BIT, EGL_NONE});
  if (core && eglMakeCurrent(d, EGL_NO_SURFACE, EGL_NO_SURFACE, core)) printf("; OpenGL %s", glGetString(GL_VERSION));
  puts("");
  eglBindAPI(EGL_OPENGL_ES_API);
  eglMakeCurrent(d, EGL_NO_SURFACE, EGL_NO_SURFACE, ctx);
  int fails = 0, cases = 0;
  static const int sizes[][2] = {{64, 64}, {61, 37}, {1024, 512}, {3600, 64}, {2048, 2048}};
  static const int rowlens[] = {0, 16, 100};   // added to the width; 0 = unset
  static const int skips[][2] = {{0, 0}, {3, 2}};
  static const int aligns[] = {4, 1, 8};
  static const struct { GLenum internal, format; int comps; const char *name; } fmts[] = {
    {GL_RGBA8, GL_RGBA, 4, "rgba8"}, {GL_R8, GL_RED, 1, "r8"}, {GL_RG8, GL_RG, 2, "rg8"}};
  for (int f = 0; f < 3; f++) for (int s = 0; s < 5; s++) for (int r = 0; r < 3; r++) for (int k = 0; k < 2; k++)
  for (int a = 0; a < 3; a++) for (int pbo = 0; pbo < 2; pbo++) for (int sub = 0; sub < 2; sub++) {
    int w = sizes[s][0], h = sizes[s][1], comps = fmts[f].comps;
    int uw = sub ? w / 2 : w, uh = sub ? h / 2 : h, ox = sub ? w / 4 : 0, oy = sub ? h / 4 : 0;
    int rowlen = rowlens[r] ? uw + rowlens[r] : 0, sp = skips[k][0], sr = skips[k][1], al = aligns[a];
    int srcw = (rowlen ? rowlen : uw), stride = (srcw * comps + al - 1) / al * al;
    if (!rowlen && sp) continue;  // skipped pixels without a row length read past each row
    size_t len = (size_t)stride * (uh + sr) + 64;
    unsigned char *src = malloc(len); memset(src, 0xEE, len);
    for (int y = 0; y < uh; y++) for (int x = 0; x < uw; x++) for (int c = 0; c < comps; c++)
      src[(size_t)(y + sr) * stride + (x + sp) * comps + c] = px(x, y, c);
    GLuint tex, fbo, buf = 0; glGenTextures(1, &tex); glBindTexture(GL_TEXTURE_2D, tex);
    glTexStorage2D(GL_TEXTURE_2D, 1, fmts[f].internal, w, h);
    if (sub) { glPixelStorei(GL_UNPACK_ALIGNMENT, 1); unsigned char *z = calloc((size_t)w * h, comps); glTexSubImage2D(GL_TEXTURE_2D, 0, 0, 0, w, h, fmts[f].format, GL_UNSIGNED_BYTE, z); free(z); }
    glPixelStorei(GL_UNPACK_ALIGNMENT, al); glPixelStorei(GL_UNPACK_ROW_LENGTH, rowlen);
    glPixelStorei(GL_UNPACK_SKIP_PIXELS, sp); glPixelStorei(GL_UNPACK_SKIP_ROWS, sr);
    if (pbo) { glGenBuffers(1, &buf); glBindBuffer(GL_PIXEL_UNPACK_BUFFER, buf); glBufferData(GL_PIXEL_UNPACK_BUFFER, len, src, GL_STREAM_DRAW); }
    glTexSubImage2D(GL_TEXTURE_2D, 0, ox, oy, uw, uh, fmts[f].format, GL_UNSIGNED_BYTE, pbo ? NULL : src);
    if (pbo) { glBindBuffer(GL_PIXEL_UNPACK_BUFFER, 0); glDeleteBuffers(1, &buf); }
    glPixelStorei(GL_UNPACK_ROW_LENGTH, 0); glPixelStorei(GL_UNPACK_SKIP_PIXELS, 0); glPixelStorei(GL_UNPACK_SKIP_ROWS, 0);
    glGenFramebuffers(1, &fbo); glBindFramebuffer(GL_FRAMEBUFFER, fbo);
    glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, tex, 0);
    unsigned char *out = malloc((size_t)w * h * 4); glPixelStorei(GL_PACK_ALIGNMENT, 1);
    glReadPixels(0, 0, w, h, GL_RGBA, GL_UNSIGNED_BYTE, out);
    long bad = 0; int bx = -1, by = -1;
    for (int y = 0; y < h; y++) for (int x = 0; x < w; x++) for (int c = 0; c < comps; c++) {
      int in = x >= ox && x < ox + uw && y >= oy && y < oy + uh;
      unsigned char want = in ? px(x - ox, y - oy, c) : 0;
      if (out[((size_t)y * w + x) * 4 + c] != want) { if (!bad) bx = x, by = y; bad++; }
    }
    cases++;
    if (bad || glGetError()) { fails++; if (fails <= 40) printf("FAIL %s %dx%d rowlen+%d skip %d,%d align %d %s %s: %ld wrong, first at %d,%d\n", fmts[f].name, w, h, rowlens[r], sp, sr, al, pbo ? "pbo" : "ptr", sub ? "sub" : "whole", bad, bx, by); }
    glBindFramebuffer(GL_FRAMEBUFFER, 0); glDeleteFramebuffers(1, &fbo); glDeleteTextures(1, &tex); free(src); free(out);
  }
  printf("%d cases, %d failed\n", cases, fails);
  return fails != 0;
}
