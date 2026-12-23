Display Capture (Rust) for OBS Studio, Windows x64

1. Test without installing: run live-test\run.cmd
   If OBS is not in Program Files: run.cmd "D:\path\to\obs-studio"

2. Install: close OBS, then copy the two folders inside "install"
   (obs-plugins and data) into the OBS folder, usually
   C:\Program Files\obs-studio

3. In OBS: Sources, +, Display Capture (Rust), choose a display.
   Do not capture the same display with the built-in Display Capture
   using the DXGI method at the same time.

Uninstall: delete
   obs-plugins\64bit\obs_rust_capture.dll
   data\obs-plugins\obs_rust_capture
