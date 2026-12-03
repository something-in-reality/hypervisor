// scenes <directory>: still scenes rendered offscreen on surfaceless EGL (GLES 3.0), each read
// back and written as <directory>/<scene>.pam (RGBA, top row first). gputest runs it on the
// device (zink on Venus) and on llvmpipe and compares the two under each scene's bound.
#include <EGL/egl.h>
#include <EGL/eglext.h>
#include <GLES3/gl3.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static const char *dir;

static unsigned char px(int x, int y, int c) { return (unsigned char)((x * 7 + y * 13 + c * 61) & 0xff); }

static GLuint shader(GLenum type, const char *src) {
  GLuint s = glCreateShader(type);
  glShaderSource(s, 1, &src, NULL);
  glCompileShader(s);
  GLint ok; glGetShaderiv(s, GL_COMPILE_STATUS, &ok);
  if (!ok) { char log[2048]; glGetShaderInfoLog(s, sizeof log, NULL, log); printf("shader: %s\n", log); exit(2); }
  return s;
}

// A program of the common vertex shader (position in pixels of a `size` target, texture
// coordinate) and the fragment shader `fs`.
static GLuint program(const char *fs) {
  static const char *vs =
    "#version 300 es\n"
    "uniform vec2 size; in vec2 pos; in vec2 uv; out vec2 v;\n"
    "void main() { v = uv; gl_Position = vec4(pos / size * 2.0 - 1.0, 0.0, 1.0); }\n";
  GLuint p = glCreateProgram();
  glAttachShader(p, shader(GL_VERTEX_SHADER, vs));
  glAttachShader(p, shader(GL_FRAGMENT_SHADER, fs));
  glBindAttribLocation(p, 0, "pos"); glBindAttribLocation(p, 1, "uv");
  glLinkProgram(p);
  GLint ok; glGetProgramiv(p, GL_LINK_STATUS, &ok);
  if (!ok) { puts("link failed"); exit(2); }
  return p;
}

// Draws the rectangle (x0,y0)-(x1,y1) in pixels of a w x h target with texture coordinates
// (u0,v0)-(u1,v1), as two triangles from client memory.
static void rect(GLuint p, int w, int h, float x0, float y0, float x1, float y1, float u0, float v0, float u1, float v1) {
  float pos[] = {x0, y0, x1, y0, x0, y1, x1, y1}, uv[] = {u0, v0, u1, v0, u0, v1, u1, v1};
  glUseProgram(p);
  glUniform2f(glGetUniformLocation(p, "size"), (float)w, (float)h);
  glBindBuffer(GL_ARRAY_BUFFER, 0);
  glEnableVertexAttribArray(0); glVertexAttribPointer(0, 2, GL_FLOAT, GL_FALSE, 0, pos);
  glEnableVertexAttribArray(1); glVertexAttribPointer(1, 2, GL_FLOAT, GL_FALSE, 0, uv);
  glViewport(0, 0, w, h);
  glDrawArrays(GL_TRIANGLE_STRIP, 0, 4);
}

static void fill(GLuint p, int w, int h, float x0, float y0, float x1, float y1) { rect(p, w, h, x0, y0, x1, y1, 0, 0, 1, 1); }

// A texture of `internal` format with a framebuffer that draws into it, bound.
static GLuint target(int w, int h, GLenum internal, GLuint *tex) {
  GLuint t, f;
  glGenTextures(1, &t); glBindTexture(GL_TEXTURE_2D, t);
  glTexStorage2D(GL_TEXTURE_2D, 1, internal, w, h);
  glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST);
  glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_NEAREST);
  glGenFramebuffers(1, &f); glBindFramebuffer(GL_FRAMEBUFFER, f);
  glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, t, 0);
  if (tex) *tex = t;
  return f;
}

static void save(const char *name, int w, int h, const unsigned char *rgba) {
  char path[512]; snprintf(path, sizeof path, "%s/%s.pam", dir, name);
  FILE *f = fopen(path, "wb");
  if (!f) { printf("cannot write %s\n", path); exit(2); }
  fprintf(f, "P7\nWIDTH %d\nHEIGHT %d\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n", w, h);
  for (int y = h - 1; y >= 0; y--) fwrite(rgba + (size_t)y * w * 4, 4, (size_t)w, f);
  fclose(f);
}

// Reads the bound read framebuffer back and saves it as `name`.
static void readback(const char *name, int w, int h) {
  unsigned char *out = malloc((size_t)w * h * 4);
  glPixelStorei(GL_PACK_ALIGNMENT, 1);
  glReadPixels(0, 0, w, h, GL_RGBA, GL_UNSIGNED_BYTE, out);
  GLenum e = glGetError();
  if (e) printf("%s: GL error 0x%x\n", name, e);
  save(name, w, h, out);
  free(out);
}

// Every pixel's colour from its own place, exact in RGBA8.
static const char *PATTERN =
  "#version 300 es\nprecision highp float; out vec4 o;\n"
  "void main() { ivec2 p = ivec2(gl_FragCoord.xy);\n"
  "  o = vec4(ivec4((p.x * 7 + p.y * 13) & 255, (p.x * 7 + p.y * 13 + 61) & 255, (p.x * 7 + p.y * 13 + 122) & 255, 255)) / 255.0; }\n";
static const char *COLOUR =
  "#version 300 es\nprecision highp float; uniform vec4 c; out vec4 o; void main() { o = c; }\n";
static const char *SAMPLE =
  "#version 300 es\nprecision highp float; uniform sampler2D t; in vec2 v; out vec4 o; void main() { o = texture(t, v); }\n";

static void colour(GLuint p, float r, float g, float b, float a) { glUseProgram(p); glUniform4f(glGetUniformLocation(p, "c"), r, g, b, a); }

// 400 glyphs of 13x17 R8 uploaded one by one into an atlas (alignment 1, rows of 13 bytes),
// then drawn texel for pixel with premultiplied blending, as a text renderer does.
static void glyphs(void) {
  int w = 512, h = 512;
  GLuint atlas; glGenTextures(1, &atlas); glBindTexture(GL_TEXTURE_2D, atlas);
  glTexStorage2D(GL_TEXTURE_2D, 1, GL_R8, 1024, 1024);
  glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST);
  glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_NEAREST);
  glPixelStorei(GL_UNPACK_ALIGNMENT, 1);
  unsigned char g[13 * 17];
  for (int i = 0; i < 400; i++) {
    for (int y = 0; y < 17; y++) for (int x = 0; x < 13; x++) g[y * 13 + x] = ((x * 31 + y * 17 + i * 7) % 5 == 0) ? 0 : px(x + i, y, i % 3);
    glTexSubImage2D(GL_TEXTURE_2D, 0, (i % 60) * 17, (i / 60) * 19, 13, 17, GL_RED, GL_UNSIGNED_BYTE, g);
  }
  target(w, h, GL_RGBA8, NULL);
  glClearColor(1, 1, 1, 1); glClear(GL_COLOR_BUFFER_BIT);
  GLuint p = program(
    "#version 300 es\nprecision highp float; uniform sampler2D t; uniform vec4 c; in vec2 v; out vec4 o;\n"
    "void main() { o = c * texture(t, v).r; }\n");
  glBindTexture(GL_TEXTURE_2D, atlas);
  glEnable(GL_BLEND); glBlendFunc(GL_ONE, GL_ONE_MINUS_SRC_ALPHA);
  for (int i = 0; i < 400; i++) {
    int ax = (i % 60) * 17, ay = (i / 60) * 19, x = (i % 30) * 16 + 8, y = (i / 30) * 36 + 4;
    colour(p, (float)(i % 4) / 3.0f * 0.5f, 0.2f, 0.4f, 1.0f);
    rect(p, w, h, x, y, x + 13, y + 17, ax / 1024.0f, ay / 1024.0f, (ax + 13) / 1024.0f, (ay + 17) / 1024.0f);
  }
  glDisable(GL_BLEND);
  readback("glyphs", w, h);
}

// Translucent rectangles over each other under four blend functions and equations.
static void blend(void) {
  int w = 256, h = 256;
  target(w, h, GL_RGBA8, NULL);
  glClearColor(0.2f, 0.3f, 0.4f, 1); glClear(GL_COLOR_BUFFER_BIT);
  GLuint p = program(COLOUR);
  glEnable(GL_BLEND);
  for (int i = 0; i < 16; i++) {
    switch (i % 4) {
      case 0: glBlendEquation(GL_FUNC_ADD); glBlendFunc(GL_ONE, GL_ONE_MINUS_SRC_ALPHA); break;
      case 1: glBlendEquation(GL_FUNC_ADD); glBlendFuncSeparate(GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA, GL_ONE, GL_ONE_MINUS_SRC_ALPHA); break;
      case 2: glBlendEquation(GL_FUNC_ADD); glBlendFunc(GL_ONE, GL_ONE); break;
      case 3: glBlendEquation(GL_MAX); break;
    }
    float a = (float)(40 + i * 12) / 255.0f;
    colour(p, a * (float)(i % 3) / 2.0f, a * 0.5f, a * (float)((i + 1) % 2), a);
    fill(p, w, h, (i % 4) * 48, (i / 4) * 48, (i % 4) * 48 + 96, (i / 4) * 48 + 96);
  }
  glBlendEquation(GL_FUNC_ADD); glDisable(GL_BLEND);
  readback("blend", w, h);
}

// Scissored clears and draws, and draws through offset viewports.
static void scissor(void) {
  int w = 256, h = 256;
  target(w, h, GL_RGBA8, NULL);
  glClearColor(0, 0, 0, 1); glClear(GL_COLOR_BUFFER_BIT);
  glEnable(GL_SCISSOR_TEST);
  for (int i = 0; i < 12; i++) {
    glScissor(i * 17 % 200, i * 29 % 190, 13 + i * 5, 7 + i * 6);
    glClearColor((float)(i * 20) / 255.0f, (float)(255 - i * 20) / 255.0f, (float)(i * 9) / 255.0f, 1);
    glClear(GL_COLOR_BUFFER_BIT);
  }
  GLuint p = program(PATTERN);
  glScissor(100, 30, 77, 151);
  fill(p, w, h, 0, 0, w, h);
  glDisable(GL_SCISSOR_TEST);
  GLuint q = program(COLOUR);
  for (int i = 0; i < 4; i++) {
    colour(q, 0.25f * i, 0.5f, 1.0f - 0.25f * i, 1);
    glUseProgram(q); glUniform2f(glGetUniformLocation(q, "size"), 64, 64);
    float pos[] = {8, 8, 56, 8, 8, 56, 56, 56};
    glEnableVertexAttribArray(0); glVertexAttribPointer(0, 2, GL_FLOAT, GL_FALSE, 0, pos);
    glDisableVertexAttribArray(1);
    glViewport(190 - i * 37, 200 - i * 50, 64, 64);
    glDrawArrays(GL_TRIANGLE_STRIP, 0, 4);
  }
  readback("scissor", w, h);
}

// A gradient and translucent rectangles drawn into an sRGB target (encode on write, blending in
// linear), then sampled from it (decode on read) into an RGBA8 target beside its raw bytes.
static void srgb(void) {
  int w = 256, h = 128;
  GLuint tex, f = target(w, h, GL_SRGB8_ALPHA8, &tex);
  glClearColor(0.1f, 0.1f, 0.1f, 1); glClear(GL_COLOR_BUFFER_BIT);
  GLuint g = program("#version 300 es\nprecision highp float; in vec2 v; out vec4 o; void main() { o = vec4(v.x, v.y, 1.0 - v.x, 1.0); }\n");
  fill(g, w, h, 0, 0, w, 64);
  GLuint p = program(COLOUR);
  glEnable(GL_BLEND); glBlendFunc(GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA);
  for (int i = 0; i < 6; i++) { colour(p, 1, 0.5f, 0.25f * (i % 4), 0.15f * (i + 1)); fill(p, w, h, i * 40, 40, i * 40 + 60, 120); }
  glDisable(GL_BLEND);
  target(w, h * 2, GL_RGBA8, NULL);
  glBindFramebuffer(GL_READ_FRAMEBUFFER, f);
  glBlitFramebuffer(0, 0, w, h, 0, h, w, h * 2, GL_COLOR_BUFFER_BIT, GL_NEAREST);
  GLuint s = program(SAMPLE);
  glBindFramebuffer(GL_READ_FRAMEBUFFER, 0);
  glBindTexture(GL_TEXTURE_2D, tex);
  rect(s, w, h * 2, 0, 0, w, h, 0, 0, 1, 1);
  GLint draw; glGetIntegerv(GL_DRAW_FRAMEBUFFER_BINDING, &draw);
  glBindFramebuffer(GL_READ_FRAMEBUFFER, (GLuint)draw);
  readback("srgb", w, h * 2);
}

// A 4x multisampled triangle fan and thin slivers, resolved by a blit.
static void msaa(void) {
  int w = 256, h = 256;
  GLuint rb, ms;
  glGenRenderbuffers(1, &rb); glBindRenderbuffer(GL_RENDERBUFFER, rb);
  glRenderbufferStorageMultisample(GL_RENDERBUFFER, 4, GL_RGBA8, w, h);
  glGenFramebuffers(1, &ms); glBindFramebuffer(GL_FRAMEBUFFER, ms);
  glFramebufferRenderbuffer(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_RENDERBUFFER, rb);
  glClearColor(0, 0, 0, 1); glClear(GL_COLOR_BUFFER_BIT);
  GLuint p = program(COLOUR);
  glUseProgram(p); glUniform2f(glGetUniformLocation(p, "size"), (float)w, (float)h);
  glViewport(0, 0, w, h);
  glDisableVertexAttribArray(1);
  for (int i = 0; i < 9; i++) {
    float pos[] = {128, 128, 128 + 120 * (float)i / 9.0f - 60, 8, 250 - (float)i * 25, 8 + (float)i * 27};
    colour(p, (float)(i % 3) / 2.0f, (float)((i + 1) % 3) / 2.0f, 1, 1);
    glEnableVertexAttribArray(0); glVertexAttribPointer(0, 2, GL_FLOAT, GL_FALSE, 0, pos);
    glDrawArrays(GL_TRIANGLES, 0, 3);
  }
  GLuint f = target(w, h, GL_RGBA8, NULL);
  glBindFramebuffer(GL_READ_FRAMEBUFFER, ms);
  glBlitFramebuffer(0, 0, w, h, 0, 0, w, h, GL_COLOR_BUFFER_BIT, GL_NEAREST);
  glBindFramebuffer(GL_FRAMEBUFFER, f);
  readback("msaa", w, h);
}

// The pattern read into a pixel buffer with a row length, skipped pixels and rows and alignment
// 8, unpacked on the CPU.
static void pack(void) {
  int w = 256, h = 256, sx = 11, sy = 7, rw = 200, rh = 190, rowlen = 237, skp = 5, skr = 3;
  target(w, h, GL_RGBA8, NULL);
  fill(program(PATTERN), w, h, 0, 0, w, h);
  size_t stride = ((size_t)rowlen * 4 + 7) / 8 * 8, len = stride * (rh + skr);
  GLuint buf; glGenBuffers(1, &buf); glBindBuffer(GL_PIXEL_PACK_BUFFER, buf);
  glBufferData(GL_PIXEL_PACK_BUFFER, (GLsizeiptr)len, NULL, GL_STREAM_READ);
  glPixelStorei(GL_PACK_ALIGNMENT, 8); glPixelStorei(GL_PACK_ROW_LENGTH, rowlen);
  glPixelStorei(GL_PACK_SKIP_PIXELS, skp); glPixelStorei(GL_PACK_SKIP_ROWS, skr);
  glReadPixels(sx, sy, rw, rh, GL_RGBA, GL_UNSIGNED_BYTE, 0);
  glPixelStorei(GL_PACK_ROW_LENGTH, 0); glPixelStorei(GL_PACK_SKIP_PIXELS, 0); glPixelStorei(GL_PACK_SKIP_ROWS, 0);
  const unsigned char *m = glMapBufferRange(GL_PIXEL_PACK_BUFFER, 0, (GLsizeiptr)len, GL_MAP_READ_BIT);
  unsigned char *out = calloc((size_t)w * h, 4);
  if (m) for (int y = 0; y < rh; y++) memcpy(out + ((size_t)(y + sy) * w + sx) * 4, m + (size_t)(y + skr) * stride + (size_t)skp * 4, (size_t)rw * 4);
  else puts("pack: map failed");
  glUnmapBuffer(GL_PIXEL_PACK_BUFFER); glBindBuffer(GL_PIXEL_PACK_BUFFER, 0); glDeleteBuffers(1, &buf);
  save("pack", w, h, out);
  free(out);
}

// A texture's mipmaps generated and sampled trilinearly at four minifications.
static void mipmap(void) {
  int n = 256;
  unsigned char *img = malloc((size_t)n * n * 4);
  for (int y = 0; y < n; y++) for (int x = 0; x < n; x++) {
    unsigned char *q = img + ((size_t)y * n + x) * 4;
    int check = ((x / 8) + (y / 8)) & 1;
    q[0] = check ? 255 : (unsigned char)x; q[1] = (unsigned char)y; q[2] = check ? 0 : 200; q[3] = 255;
  }
  GLuint t; glGenTextures(1, &t); glBindTexture(GL_TEXTURE_2D, t);
  glTexStorage2D(GL_TEXTURE_2D, 9, GL_RGBA8, n, n);
  glPixelStorei(GL_UNPACK_ALIGNMENT, 4);
  glTexSubImage2D(GL_TEXTURE_2D, 0, 0, 0, n, n, GL_RGBA, GL_UNSIGNED_BYTE, img);
  glGenerateMipmap(GL_TEXTURE_2D);
  glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR_MIPMAP_LINEAR);
  glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
  free(img);
  int w = 256, h = 128;
  target(w, h, GL_RGBA8, NULL);
  glClearColor(0, 0, 0, 1); glClear(GL_COLOR_BUFFER_BIT);
  glBindTexture(GL_TEXTURE_2D, t);
  GLuint s = program(SAMPLE);
  rect(s, w, h, 0, 0, 100, 100, 0, 0, 1, 1);
  rect(s, w, h, 110, 0, 160, 50, 0, 0, 1, 1);
  rect(s, w, h, 170, 0, 195, 25, 0, 0, 1, 1);
  rect(s, w, h, 110, 60, 250, 120, 0.1f, 0.2f, 0.9f, 0.7f);
  readback("mipmap", w, h);
}

// A separable 9-tap blur, horizontal into a target of 2/3 the size and vertical back, with
// linear sampling between the passes.
static void blur(void) {
  int w = 256, h = 256, sw = 171, sh = 171;
  GLuint src; target(w, h, GL_RGBA8, &src);
  fill(program(PATTERN), w, h, 0, 0, w, h);
  GLuint p = program(
    "#version 300 es\nprecision highp float; uniform sampler2D t; uniform vec2 step; in vec2 v; out vec4 o;\n"
    "void main() { float k[5] = float[](0.227027, 0.1945946, 0.1216216, 0.054054, 0.016216);\n"
    "  vec4 s = texture(t, v) * k[0];\n"
    "  for (int i = 1; i < 5; i++) s += (texture(t, v + step * float(i)) + texture(t, v - step * float(i))) * k[i];\n"
    "  o = s; }\n");
  GLuint mid; target(sw, sh, GL_RGBA8, &mid);
  glBindTexture(GL_TEXTURE_2D, src);
  glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
  glUseProgram(p); glUniform2f(glGetUniformLocation(p, "step"), 1.0f / w, 0);
  rect(p, sw, sh, 0, 0, sw, sh, 0, 0, 1, 1);
  target(w, h, GL_RGBA8, NULL);
  glBindTexture(GL_TEXTURE_2D, mid);
  glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
  glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
  glUseProgram(p); glUniform2f(glGetUniformLocation(p, "step"), 0, 1.0f / sh);
  rect(p, w, h, 0, 0, w, h, 0, 0, 1, 1);
  readback("blur", w, h);
}

// Blits of the pattern: flipped, scaled by two, and a region copied into a texture.
static void blit(void) {
  int w = 256, h = 256;
  GLuint src = target(w, h, GL_RGBA8, NULL);
  fill(program(PATTERN), w, h, 0, 0, w, h);
  GLuint copy; target(64, 64, GL_RGBA8, &copy);
  glBindFramebuffer(GL_READ_FRAMEBUFFER, src);
  glCopyTexSubImage2D(GL_TEXTURE_2D, 0, 0, 0, 33, 47, 64, 64);
  GLuint dst = target(w, h, GL_RGBA8, NULL);
  glClearColor(0, 0, 0, 1); glClear(GL_COLOR_BUFFER_BIT);
  glBindFramebuffer(GL_READ_FRAMEBUFFER, src);
  glBlitFramebuffer(0, 0, 128, 128, 0, 128, 128, 0, GL_COLOR_BUFFER_BIT, GL_NEAREST);
  glBlitFramebuffer(40, 60, 104, 124, 128, 0, 256, 128, GL_COLOR_BUFFER_BIT, GL_NEAREST);
  glBindFramebuffer(GL_READ_FRAMEBUFFER, dst);
  glBindTexture(GL_TEXTURE_2D, copy);
  rect(program(SAMPLE), w, h, 64, 160, 128, 224, 0, 0, 1, 1);
  readback("blit", w, h);
}

// A 3600x2338 texture, the panel's size, uploaded from a pixel buffer with a row length and then
// a strip of it from memory, shown at a quarter of its size by fetching texel (4x+1, 4y+1).
static void large(void) {
  int w = 3600, h = 2338, rowlen = 3616;
  size_t len = (size_t)rowlen * h * 4;
  unsigned char *img = malloc(len);
  for (int y = 0; y < h; y++) for (int x = 0; x < rowlen; x++) for (int c = 0; c < 4; c++)
    img[((size_t)y * rowlen + x) * 4 + c] = c == 3 ? 255 : px(x, y, c);
  GLuint t; glGenTextures(1, &t); glBindTexture(GL_TEXTURE_2D, t);
  glTexStorage2D(GL_TEXTURE_2D, 1, GL_RGBA8, w, h);
  GLuint buf; glGenBuffers(1, &buf); glBindBuffer(GL_PIXEL_UNPACK_BUFFER, buf);
  glBufferData(GL_PIXEL_UNPACK_BUFFER, (GLsizeiptr)len, img, GL_STREAM_DRAW);
  glPixelStorei(GL_UNPACK_ALIGNMENT, 4); glPixelStorei(GL_UNPACK_ROW_LENGTH, rowlen);
  glTexSubImage2D(GL_TEXTURE_2D, 0, 0, 0, w, h, GL_RGBA, GL_UNSIGNED_BYTE, 0);
  glBindBuffer(GL_PIXEL_UNPACK_BUFFER, 0); glDeleteBuffers(1, &buf);
  for (size_t i = 0; i < (size_t)rowlen * 300 * 4; i++) img[i] = (unsigned char)(255 - img[i]) | (i % 4 == 3 ? 255 : 0);
  glTexSubImage2D(GL_TEXTURE_2D, 0, 0, 1000, w, 300, GL_RGBA, GL_UNSIGNED_BYTE, img);
  glPixelStorei(GL_UNPACK_ROW_LENGTH, 0);
  free(img);
  target(900, 584, GL_RGBA8, NULL);
  glBindTexture(GL_TEXTURE_2D, t);
  fill(program("#version 300 es\nprecision highp float; uniform highp sampler2D t; out vec4 o;\n"
               "void main() { o = texelFetch(t, ivec2(gl_FragCoord.xy) * 4 + 1, 0); }\n"),
       900, 584, 0, 0, 900, 584);
  readback("large", 900, 584);
}

int main(int argc, char **argv) {
  if (argc != 2) { puts("usage: gputest-scenes <directory>"); return 2; }
  dir = argv[1];
  EGLDisplay d = eglGetPlatformDisplay(EGL_PLATFORM_SURFACELESS_MESA, EGL_DEFAULT_DISPLAY, NULL);
  if (!eglInitialize(d, NULL, NULL)) { puts("no EGL"); return 2; }
  eglBindAPI(EGL_OPENGL_ES_API);
  EGLConfig cfg; EGLint n;
  eglChooseConfig(d, (EGLint[]){EGL_SURFACE_TYPE, EGL_PBUFFER_BIT, EGL_RENDERABLE_TYPE, EGL_OPENGL_ES3_BIT, EGL_NONE}, &cfg, 1, &n);
  EGLContext ctx = eglCreateContext(d, cfg, EGL_NO_CONTEXT, (EGLint[]){EGL_CONTEXT_MAJOR_VERSION, 3, EGL_NONE});
  if (!eglMakeCurrent(d, EGL_NO_SURFACE, EGL_NO_SURFACE, ctx)) { puts("no context"); return 2; }
  printf("renderer: %s\n", glGetString(GL_RENDERER));
  glyphs(); blend(); scissor(); srgb(); msaa(); pack(); mipmap(); blur(); blit(); large();
  glFinish();
  return 0;
}
