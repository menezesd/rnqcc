/* Exercise the EGL loader, GLSL compiler, rasterizer and pixel readback. */
#include <EGL/egl.h>
#include <GLES2/gl2.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define CHECK(expr) do { if (!(expr)) { \
    fprintf(stderr, "%s failed, EGL %#x GL %#x\n", #expr, eglGetError(), glGetError()); \
    exit(1); \
} } while (0)

static GLuint shader(GLenum type, const char *text)
{
    GLuint id = glCreateShader(type);
    CHECK(id);
    glShaderSource(id, 1, &text, NULL);
    glCompileShader(id);
    GLint ok;
    glGetShaderiv(id, GL_COMPILE_STATUS, &ok);
    if (!ok) {
        char log[2048];
        glGetShaderInfoLog(id, sizeof(log), NULL, log);
        fprintf(stderr, "Shader failed\n%s\n", log);
        exit(1);
    }
    return id;
}

int main(void)
{
    const EGLint format[] = {
        EGL_SURFACE_TYPE, EGL_PBUFFER_BIT, EGL_RENDERABLE_TYPE, EGL_OPENGL_ES2_BIT,
        EGL_RED_SIZE, 8, EGL_GREEN_SIZE, 8, EGL_BLUE_SIZE, 8, EGL_ALPHA_SIZE, 8,
        EGL_NONE,
    };
    const EGLint size[] = { EGL_WIDTH, 32, EGL_HEIGHT, 32, EGL_NONE };
    const EGLint version[] = { EGL_CONTEXT_CLIENT_VERSION, 2, EGL_NONE };
    EGLDisplay d = eglGetDisplay(EGL_DEFAULT_DISPLAY);
    CHECK(d != EGL_NO_DISPLAY && eglInitialize(d, NULL, NULL));
    CHECK(eglBindAPI(EGL_OPENGL_ES_API));
    EGLConfig config;
    EGLint count;
    CHECK(eglChooseConfig(d, format, &config, 1, &count) && count == 1);
    EGLSurface buffer = eglCreatePbufferSurface(d, config, size);
    CHECK(buffer != EGL_NO_SURFACE);
    EGLContext ctx = eglCreateContext(d, config, EGL_NO_CONTEXT, version);
    CHECK(ctx != EGL_NO_CONTEXT && eglMakeCurrent(d, buffer, buffer, ctx));
    const char *renderer = (const char *)glGetString(GL_RENDERER);
    CHECK(renderer && strstr(renderer, "softpipe"));
    GLuint vs = shader(GL_VERTEX_SHADER,
        "attribute vec2 position; void main() { gl_Position = vec4(position, 0., 1.); }");
    GLuint fs = shader(GL_FRAGMENT_SHADER,
        "precision mediump float; void main() {"
        "gl_FragColor = vec4(gl_FragCoord.xy / 32., 0.25, 1.); }");
    GLuint program = glCreateProgram();
    glAttachShader(program, vs);
    glAttachShader(program, fs);
    glBindAttribLocation(program, 0, "position");
    glLinkProgram(program);
    GLint ok;
    glGetProgramiv(program, GL_LINK_STATUS, &ok);
    CHECK(ok);
    glUseProgram(program);
    const GLfloat vertices[] = {-1, -1, 3, -1, -1, 3};
    glVertexAttribPointer(0, 2, GL_FLOAT, GL_FALSE, 0, vertices);
    glEnableVertexAttribArray(0);
    glViewport(0, 0, 32, 32);
    glDrawArrays(GL_TRIANGLES, 0, 3);
    unsigned char pixels[32][32][4];
    glReadPixels(0, 0, 32, 32, GL_RGBA, GL_UNSIGNED_BYTE, pixels);
    CHECK(glGetError() == GL_NO_ERROR);
    for (int y = 0; y < 32; ++y) {
        for (int x = 0; x < 32; ++x) {
            unsigned char *p = pixels[y][x];
            CHECK(abs(p[0] - ((2*x+1)*255+32)/64) <= 1);
            CHECK(abs(p[1] - ((2*y+1)*255+32)/64) <= 1);
            CHECK(abs(p[2] - 64) <= 1 && p[3] == 255);
        }
    }
    printf("PASS %s interpolated colors, 1024 pixels\n", renderer);
    glDeleteProgram(program);
    glDeleteShader(vs);
    glDeleteShader(fs);
    CHECK(eglMakeCurrent(d, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT));
    CHECK(eglDestroyContext(d, ctx));
    CHECK(eglDestroySurface(d, buffer));
    CHECK(eglTerminate(d));
    return 0;
}
