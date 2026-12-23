/* Runs the plugin inside a real libobs with the synthetic backend and checks the
 * composited output.
 * Usage: host <plugin.so> <plugin data> <libobs data> <graphics module> <allocations libobs itself leaks>
 *        host --baseline "" <libobs data> <graphics module>   (prints that number) */
#include <obs.h>
#include <obs-nix-platform.h>
#include <util/bmem.h>
#include <util/platform.h>
#include <X11/Xlib.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define FPS 240
#define CX 128
#define CY 96

struct seen {
	volatile long frames, distinct, backwards, pointer_wrong, outside_wrong, blank;
	uint32_t last;
};

static struct seen seen;
static int failures;

#define CHECK(cond, ...)                                   \
	do {                                               \
		bool ok_ = (cond);                         \
		printf("%s  ", ok_ ? "ok  " : "FAIL");     \
		printf(__VA_ARGS__);                       \
		printf("\n");                              \
		failures += !ok_;                          \
	} while (0)

static uint32_t pixel(const struct video_data *f, int x, int y)
{
	uint32_t p;
	memcpy(&p, f->data[0] + y * f->linesize[0] + x * 4, 4);
	return p & 0xFFFFFF;
}

static void on_frame(void *param, struct video_data *f)
{
	UNUSED_PARAMETER(param);
	uint32_t sequence = pixel(f, 40, 20) >> 8;
	seen.frames++;
	if (!pixel(f, 40, 20)) {
		seen.blank++;
		return;
	}
	if (sequence != seen.last)
		seen.distinct++;
	if (sequence < seen.last)
		seen.backwards++;
	seen.last = sequence;
	seen.pointer_wrong += pixel(f, 9, 9) != 0x0000FF;
	seen.outside_wrong += pixel(f, 100, 80) != 0;
}

static struct seen observe(uint32_t settle_ms, uint32_t ms)
{
	os_sleep_ms(settle_ms);
	memset(&seen, 0, sizeof(seen));
	os_sleep_ms(ms);
	return seen;
}

static obs_source_t *make(const char *name, const char *monitor)
{
	obs_data_t *s = obs_data_create();
	obs_data_set_string(s, "monitor_id", monitor);
	obs_source_t *source = obs_source_create_private("rust_monitor_capture", name, s);
	obs_data_release(s);
	return source;
}

int main(int argc, char **argv)
{
	const bool baseline = argc == 5 && !strcmp(argv[1], "--baseline");
	if (!baseline && argc != 6)
		return 2;
	obs_set_nix_platform(OBS_NIX_PLATFORM_X11_EGL);
	obs_set_nix_platform_display(XOpenDisplay(NULL));
	const bool started = obs_startup("en-US", NULL, NULL);
	if (!baseline)
		CHECK(started, "libobs %s started", obs_get_version_string());
	obs_add_data_path(argv[3]);

	struct obs_video_info ovi = {.graphics_module = argv[4], .fps_num = FPS, .fps_den = 1,
				     .base_width = CX, .base_height = CY, .output_width = CX, .output_height = CY,
				     .output_format = VIDEO_FORMAT_BGRA, .colorspace = VIDEO_CS_SRGB,
				     .range = VIDEO_RANGE_FULL};
	if (obs_reset_video(&ovi) != OBS_VIDEO_SUCCESS) {
		printf("FAIL  no video\n");
		return 1;
	}

	if (baseline) {
		os_sleep_ms(200);
		obs_shutdown();
		printf("%ld\n", bnum_allocs());
		return 0;
	}

	obs_module_t *module = NULL;
	CHECK(obs_open_module(&module, argv[1], argv[2]) == MODULE_SUCCESS, "module opens");
	CHECK(module && obs_init_module(module), "module loads");
	const char *name = obs_source_get_display_name("rust_monitor_capture");
	CHECK(name && !strcmp(name, "Display Capture (Rust)"), "registered and localised as '%s'", name);

	obs_properties_t *props = obs_get_source_properties("rust_monitor_capture");
	obs_property_t *list = obs_properties_get(props, "monitor_id");
	CHECK(obs_property_list_item_count(list) == 1 &&
		      !strcmp(obs_property_list_item_name(list, 0), "Synthetic: 64x48 @ 0,0 (Primary Monitor)"),
	      "display listed as '%s'", obs_property_list_item_name(list, 0));
	obs_properties_destroy(props);

	obs_source_t *unset = obs_source_create_private("rust_monitor_capture", "unset", NULL);
	props = obs_source_properties(unset);
	list = obs_properties_get(props, "monitor_id");
	CHECK(obs_property_list_item_disabled(list, 0) && obs_property_list_item_count(list) == 2,
	      "unconfigured source offers '%s'", obs_property_list_item_name(list, 0));
	obs_properties_destroy(props);

	obs_source_t *a = make("a", "SYNTHETIC"), *b = make("b", "SYNTHETIC");
	CHECK(obs_source_get_width(a) == 0, "no size before capture starts");
	obs_add_raw_video_callback(NULL, on_frame, NULL);
	obs_set_output_source(0, a);
	obs_set_output_source(1, b);
	/* The long settling time covers shader compilation with a cold cache. */
	struct seen s = observe(1500, 5000);
	CHECK(obs_source_get_width(a) == 64 && obs_source_get_height(a) == 48, "size is 64x48");
	CHECK(s.frames > 0 && s.blank == 0, "%ld frames composited, %ld blank", s.frames, s.blank);
	CHECK(s.distinct >= s.frames * 98 / 100, "%ld of %ld output frames show a new capture", s.distinct, s.frames);
	CHECK(s.backwards == 0, "frames never go backwards (%ld)", s.backwards);
	CHECK(s.pointer_wrong == 0 && s.outside_wrong == 0, "pointer and bounds are pixel-exact (%ld, %ld)",
	      s.pointer_wrong, s.outside_wrong);

	obs_data_t *settings = obs_data_create();
	obs_data_set_string(settings, "monitor_id", "SYNTHETIC-90");
	obs_source_update(a, settings);
	obs_data_release(settings);
	obs_set_output_source(1, NULL);
	s = observe(100, 300);
	CHECK(obs_source_get_width(a) == 48 && obs_source_get_height(a) == 64 && s.blank == 0 && s.outside_wrong == 0,
	      "switching to a rotated display gives 48x64");

	for (int i = 0; i < 50; i++) {
		obs_set_output_source(0, i & 1 ? a : unset);
		os_sleep_ms(10);
	}
	s = observe(100, 300);
	CHECK(s.frames > 0 && s.blank == 0, "still capturing after 50 hide/show cycles");

	obs_set_output_source(0, NULL);
	os_sleep_ms(100);
	CHECK(obs_source_get_width(a) == 0, "hidden source releases the display");

	/* Leave one source capturing so that shutdown happens under load. */
	obs_set_output_source(0, b);
	os_sleep_ms(100);
	obs_remove_raw_video_callback(on_frame, NULL);
	obs_set_output_source(0, NULL);
	obs_source_release(a);
	obs_source_release(b);
	obs_source_release(unset);
	obs_shutdown();
	CHECK(bnum_allocs() == atol(argv[5]), "%ld allocations left, %s without the plugin", bnum_allocs(), argv[5]);
	printf(failures ? "%d FAILED\n" : "all passed\n", failures);
	return failures != 0;
}
