#ifndef _WMOS_STDIO_H
#define _WMOS_STDIO_H
#include <stddef.h>
#include <stdarg.h>
#define EOF (-1)
#define SEEK_SET 0
#define SEEK_CUR 1
#define SEEK_END 2
typedef struct _WMOS_FILE FILE;
extern FILE *stdin;
extern FILE *stdout;
extern FILE *stderr;
FILE *fopen(const char *path, const char *mode);
int   fclose(FILE *f);
int   fflush(FILE *f);
int   feof(FILE *f);
int   ferror(FILE *f);
size_t fread(void *ptr, size_t size, size_t nmemb, FILE *f);
size_t fwrite(const void *ptr, size_t size, size_t nmemb, FILE *f);
int   fgetc(FILE *f);
int   getchar(void);
int   fputc(int c, FILE *f);
int   putchar(int c);
int   fputs(const char *s, FILE *f);
int   puts(const char *s);
char *fgets(char *s, int size, FILE *f);
int   fseek(FILE *f, long offset, int whence);
long  ftell(FILE *f);
void  rewind(FILE *f);
int   remove(const char *path);
int   rename(const char *oldpath, const char *newpath);
void  perror(const char *s);
int   vsnprintf(char *str, size_t size, const char *fmt, va_list ap);
int   snprintf(char *str, size_t size, const char *fmt, ...);
int   sprintf(char *str, const char *fmt, ...);
int   vfprintf(FILE *f, const char *fmt, va_list ap);
int   fprintf(FILE *f, const char *fmt, ...);
int   printf(const char *fmt, ...);
#endif
