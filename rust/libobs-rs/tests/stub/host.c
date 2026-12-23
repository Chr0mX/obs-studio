/* Stands in for the parts of libobs that the compared code calls but does not contain. */

#include <stdarg.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include <util/base.h>
#include <util/c99defs.h>
#include <util/platform.h>
#include <util/threading.h>

struct obs_video_info;

/* The log of each thread is kept for tests to compare. */
static THREAD_LOCAL char log_text[1 << 16];
static THREAD_LOCAL size_t log_size;

void blogva(int level, const char *format, va_list args)
{
	if (level >= LOG_DEBUG) {
		return;
	}

	size_t room = sizeof(log_text) - log_size;
	int size = snprintf(log_text + log_size, room, "%d ", level);
	size += vsnprintf(log_text + log_size + size, room - size, format, args);
	if ((size_t)size + 1 < room) {
		log_size += size;
		log_text[log_size++] = '\n';
	}
}

void blog(int level, const char *format, ...)
{
	va_list args;
	va_start(args, format);
	blogva(level, format, args);
	va_end(args);
}

/* Returns the log since the last call. */
const char *take_log(size_t *size)
{
	*size = log_size;
	log_size = 0;
	return log_text;
}

OBS_NORETURN void bcrash(const char *format, ...)
{
	va_list args;
	va_start(args, format);
	vfprintf(stderr, format, args);
	va_end(args);
	abort();
}

bool obs_get_video_info(struct obs_video_info *info)
{
	UNUSED_PARAMETER(info);
	return false;
}

/* Runs the Rust version. reference.c has the same for C. */
#define DUMP(name) dump_##name
#include "dump.h"

#ifdef _WIN32

/* platform-windows.c needs more of libobs than these tests have. */

#include <windows.h>

uint64_t os_gettime_ns(void)
{
	return GetTickCount64() * 1000000;
}

int os_unlink(const char *path)
{
	return DeleteFileA(path) ? 0 : -1;
}

int os_rename(const char *from, const char *to)
{
	return MoveFileExA(from, to, MOVEFILE_REPLACE_EXISTING) ? 0 : -1;
}

int os_safe_replace(const char *target, const char *from, const char *backup)
{
	if (backup) {
		MoveFileExA(target, backup, MOVEFILE_REPLACE_EXISTING);
	}
	return os_rename(from, target);
}

int os_mkdir(const char *path)
{
	return CreateDirectoryA(path, NULL) ? MKDIR_SUCCESS : MKDIR_ERROR;
}

void os_breakpoint(void) {}

void os_oom(void) {}

#else

void *dbus_sleep_info_create(void)
{
	return NULL;
}

void dbus_inhibit_sleep(void *dbus, const char *sleep, bool active)
{
	UNUSED_PARAMETER(dbus);
	UNUSED_PARAMETER(sleep);
	UNUSED_PARAMETER(active);
}

void dbus_sleep_info_destroy(void *dbus)
{
	UNUSED_PARAMETER(dbus);
}

void *portal_inhibit_info_create(void)
{
	return NULL;
}

void portal_inhibit(void *portal, const char *reason, bool active)
{
	UNUSED_PARAMETER(portal);
	UNUSED_PARAMETER(reason);
	UNUSED_PARAMETER(active);
}

void portal_inhibit_info_destroy(void *portal)
{
	UNUSED_PARAMETER(portal);
}

#endif
