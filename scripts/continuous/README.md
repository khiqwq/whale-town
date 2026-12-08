# WHA-1 continuous run helpers

Local live state lives in `/workspace/whale-town/.runtime/` (gitignored secrets/pids/logs).

- `./.runtime/start-all.sh` — idempotent start (mingyue live + parallel dsh + RPM hammer + git sync)
- `./.runtime/stop-all.sh` — clean stop (also auto on 2026-12-14 Asia/Tokyo)
- Deadline: through **2026-12-13 Asia/Tokyo**
- Target: ~5000 RPM via CodeFlow `deepseek-ai/DeepSeek-V4.1-Flash`
