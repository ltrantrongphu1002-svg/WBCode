# WB Code — Roadmap triển khai

**Nhánh:** `feat/phase1-bench-runtime-tuning` (tạo từ Phase 0 CI-green head `999e973`)  
**Điểm bắt đầu audit:** `9326efda32945d62b81940f9e03a42c7974e20d8`  
**Main tại thời điểm audit:** `21e8ed92b7f601f66e80923b2942a0d41507a81a`  
**Trạng thái tổng:** Phase 1 benchmark foundation đã qua full CI #364 tại `fbb35cb`. Windows x64 preview đã build và đóng gói thành công tại commit `9a8e24f`, workflow #53314483660; Linux quality gate cũng pass tại workflow #53314483667. Native Windows build/CLI smoke test và 8 checksum trong gói đã được xác nhận. Inference với GGUF thật vẫn **CHƯA KIỂM CHỨNG** vì chưa có model thử nghiệm.

> Ký hiệu: `[ ]` chưa làm; `[~]` đã có thay đổi trong branch nhưng chưa được xác nhận bởi full quality gate; `[x]` đã có bằng chứng kiểm thử phù hợp. Test unit không nạp GGUF không chứng minh inference thật hoạt động. Nếu thiếu model hoặc nền tảng kiểm thử, ghi **CHƯA KIỂM CHỨNG**.

## Bất biến bắt buộc

- [ ] Một model GGUF, một instance; chỉ `wb-llm` gọi llama.cpp; tối đa 5 role coding tuần tự.
- [ ] Không tải/tạo/fine-tune model; không thêm embedding/reranker/router/fallback.
- [ ] `unsafe_code = "forbid"` toàn workspace.
- [ ] Local-first; mạng mặc định tắt, mọi truy cập từ xa cần opt-in; không telemetry.
- [ ] Tất cả file/web/MCP/process/model content là untrusted.
- [ ] Ghi file và chạy lệnh qua policy + phê duyệt tường minh.
- [ ] CLI hiện có và `wb.toml` v1 tương thích.
- [ ] Tiếng Việt mặc định, tiếng Anh được hỗ trợ.
- [ ] Không panic/unwrap trên đường xử lý dữ liệu bên ngoài.

## Phase 0 — Chạy đúng (đang thực hiện)

### P0 — xác nhận và sửa lỗi blocker
- [x] UTF-8 streaming: reserve đủ dung lượng cho từng chunk và flush; byte invalid/incomplete thay bằng U+FFFD; regression test pass.
- [x] Regression test tiếng Việt + emoji chia qua token, invalid sequence và flush tail đã pass.
- [x] Chat template GGUF metadata + `--chat-template FILE`; CLI, agent, edit planner, GUI tách system/user; API áp dụng BOS một lần; compile/CI pass. Interoperability với GGUF thật vẫn **CHƯA KIỂM CHỨNG**.
- [x] Chat template tokenize user/source span ở chế độ plaintext; regression test special-token pass.
- [x] Preview unified diff hunk/phân trang 60 dòng; q hủy review trước APPLY; regression test thay đổi dòng 150 pass.
- [x] Sanitizer cho ANSI/C0/C1/bidi trong output model, skill, search và diff; các regression tests pass.
- [x] Auto context binary-search context lớn nhất trong training limit vừa budget/RAM sau load; helper tests pass. Memory protection vẫn là cooperative estimate, không phải hard limit.
- [x] CI read-only, action pin theo commit SHA và lockfile đã commit; toàn bộ quality gate xanh trên workflow #53136411011.
- [x] Hai Clippy warning ban đầu trong `wb-search` đã sửa; full workspace Clippy pass tại workflow #53136411011.

### P0 — kiểm chứng kiến trúc inference
- [~] Có `ChatBackend` object-safe; `LocalModel` là backend production duy nhất; agent loop phụ thuộc trait, fake backend tests đã thêm.
- [x] Fake backend tests cho 3 role tuần tự, handoff, stream, backend error và callback error đã pass trong workspace tests của workflow #53136411011.
- [~] Đã thêm opt-in integration test `WB_TEST_MODEL` (và `WB_TEST_CHAT_TEMPLATE` override); **CHƯA KIỂM CHỨNG** — CI không nhận model và test harness bỏ qua khi biến môi trường không được đặt.
- [~] CI #51950809595 (head merge #10, 2026-12-26): toàn bộ bước trước workspace tests đều xanh; test duy nhất fail là CLI test truyền `--agents 5` nhưng assertion kỳ vọng `agents: 0`. Đã sửa assertion về 5 và bổ sung test độc lập xác nhận mặc định không có `--agents` vẫn là 0; chờ CI chạy lại trên nhánh sửa lỗi.
- [x] Full GitHub Actions workflow #53136411011 trên head `999e973` đã pass: single-model, lockfile, fmt, Clippy, desktop check, JS/JSON, workspace tests, CLI smoke và cargo audit.
- [ ] **CHƯA KIỂM CHỨNG** — chưa có GGUF model được cung cấp trong môi trường.

**Ghi chú audit ban đầu**
- Audit baseline: `decode_to_string` từng được gọi với String rỗng; fix/regression test nằm trong commit `c153083`, chờ full CI.
- Audit baseline: raw prompt từng được tokenize trực tiếp; chat template và tách trust boundary đã thêm sau audit, chờ compile/CI.
- Audit baseline: diff cũ giới hạn 120 dòng; đã thay bằng unified diff hunk + paging và test cuối file, chờ CI.
- Audit baseline: auto context từng dùng thẳng `n_ctx_train`; giờ có binary search theo estimate/budget, chưa được benchmark trên model thật.
- Audit baseline: CI từng có quyền ghi và tự sửa lockfile; workflow hiện read-only, actions SHA pinned; lockfile đã được đồng bộ thủ công.
- Workflow #51946808408 ở head `7796cbd` dừng tại `cargo fmt --check`; log báo các diff rustfmt, chưa chạy Clippy/test ở head đó. Sau đó đã áp dụng formatting fixes.
- Workflow #51950809595 ở head merge `6be7e97` chạy tới `cargo test --locked --workspace`; 1/13 test CLI fail vì assertion tự mâu thuẫn với argv (`--agents 5` nhưng mong đợi 0). Đây là lỗi test, không phải parser: Clap đã nhận giá trị được truyền; fix điều chỉnh assertion và thêm test riêng cho default auto-selection.
- CI #352 tại head `8da0fa1`: format, Clippy và desktop checks xanh; toàn bộ 14 test CLI đã xanh sau fix trên. Workspace tests tiếp tục và lộ một test UTF-8 sai giả định: `encoding_rs::Decoder` hoạt động incremental và được phép buffer byte cuối chunk khi `last=false`. Sửa regression test để chứng minh malformed byte cuối chunk được buffer ở `last=false` và thay bằng U+FFFD ở lần flush `last=true`; kiểm tra incomplete sequence cũng được flush tương tự.
- Đã đọc README và ADR 0001–0006. Các crate memory/safety/MCP/browser/eval/TUI còn scaffold; chưa được coi là implement xong.
- Chat template: không thêm llama dependency; API `ChatTemplates` của llama-cpp-4 0.9.0 được dùng; compile và model interoperability vẫn cần CI/model test.

## Phase 1 — Hiệu năng có số đo (chỉ bắt đầu khi Phase 0 xanh)

- [~] Thêm `wb bench` với model + prompt SHA-256, load time, TTFT, prefill/decode tok/s, highest sampled RSS, context, CPU/RAM metadata và JSON output; CI chỉ xác nhận compile/test/CLI, chưa chạy trên GGUF thật.
- [x] Clippy build phát hiện `sha2 0.11.3` digest dùng `hybrid-array`, không implement `LowerHex`; đã thay bằng encoder hex lowercase tường minh và thêm test vector SHA-256 chuẩn cho `abc`.
- [x] CI #53254652376 (workflow #364, head `fbb35cb`) passed all 14 steps: one-model architecture, lockfile, fmt, Clippy, Tauri desktop compile, frontend validation, workspace tests, CLI smoke tests and cargo audit. Real GGUF inference remains **CHƯA KIỂM CHỨNG**.
- [ ] Ghi baseline thật trong `docs/benchmarks.md` trên máy đích với đúng model GGUF; hiện **CHƯA KIỂM CHỨNG** vì chưa có model/GPU local.
- [ ] Một inference thread sở hữu model và context lâu dài, request qua channel; không self-referential struct.
- [ ] KV/prefix reuse; đưa static system policy và source prefix lên trước, role-specific/user suffix sau.
- [~] Tách `--threads` (token generation) và `--threads-batch` (prompt/batch evaluation) trong runtime, CLI, WB Studio và benchmark JSON v2. `0` kế thừa số luồng generation để giữ nguyên mặc định. Chưa có GGUF/máy đích để đo hiệu năng thực; tối ưu `n_batch`/`n_ubatch`, mmap, flash attention và KV types vẫn đang chờ benchmark có kiểm soát.
- [ ] GPU qua Cargo feature tùy chọn `cuda`/`metal`/`vulkan`, CPU vẫn mặc định; kiểm chứng theo OS/hardware.
- [ ] Đếm token bằng tokenizer thật; luôn chừa output budget.
- [ ] Ctrl-C cancellation; streaming có backpressure/bounded channel.
- [ ] `balanced`/`power` có hành vi đo được, không chỉ là label.
- [ ] Bảng trước/sau; bỏ tối ưu không cải thiện số đo.

## Phase 2 — Hiểu codebase

- [ ] Tách repo indexing toàn cục khỏi task-context retrieval.
- [ ] Đọc `.gitignore` và `.wbignore` với semantics xác định, không follow symlink.
- [ ] BM25 lexical retrieval, symbol search, import/reference links, git diff; không embedding.
- [ ] Tree-sitter TS/JS, Python, Go, Java, C/C++; giữ `syn` trừ khi có benchmark/lý do kỹ thuật.
- [ ] Incremental cache theo content hash/mtime; chọn đúng symbol/line spans.
- [ ] Test retrieval trên repo mẫu, gồm file sửa ở ngoài 80 file đầu.

## Phase 3 — An toàn và công cụ

- [ ] `wb-safety`: policy allow/ask/deny theo tool, path và argv; mặc định deny khi chưa có policy.
- [ ] Secret detection theo nội dung + redaction; audit log không lưu secret.
- [ ] `wb-tools`: list/search/read range, git status/diff, process runner nhận argv (không shell string).
- [ ] Process runner: timeout, output bound, environment allowlist, kill process tree, platform-specific semantics.
- [ ] Nêu rõ giới hạn isolation/sandbox cho từng OS; allowlist không được gọi là sandbox.
- [ ] Transaction nhiều file có journal, rollback và phục hồi sau crash; thêm `wb undo`.
- [ ] Giữ CRLF/LF; chống traversal, symlink/race có hiểu biết rõ về giới hạn OS.
- [ ] Tests: traversal, symlink, source prompt injection, cấm argv, crash giữa transaction, log redaction.

## Phase 4 — Agent loop thật

- [ ] Plan → tool call → observation → edit → test → bounded repair loop.
- [ ] Giới hạn vòng lặp, token, thời gian và tool budgets.
- [ ] GBNF/JSON schema cho tool call/edit plan nếu binding hỗ trợ; nếu không thì validate + retry hữu hạn.
- [ ] Role count tự thích ứng; handoff có schema, không cắt mù theo ký tự.
- [ ] Lưu/resume phiên; `wb chat` REPL; `--dry-run`, JSON output.
- [ ] Benchmark agent trên repo mẫu test đỏ; agent sửa được hoặc dừng đúng khi không thể.

## Phase 5 — Mở rộng capability

- [ ] `wb-memory`: working/project/long-term local store (SQLite FTS5 hoặc tương đương), inspect/edit/delete, không lưu secret.
- [ ] `wb-search`: provider cấu hình, mạng mặc định off, trích dẫn nguồn, đối chiếu độc lập nhiều nguồn.
- [ ] `wb-mcp`: client stdio/HTTP rồi server theo spec hiện hành; mọi tool call đi qua safety.
- [ ] `wb-browser`: đọc tài liệu/điều khiển CDP có opt-in, chống SSRF/rebinding tới IP nội bộ.
- [ ] Test offline, timeout, permission denial, malicious response, redaction.

## Phase 6 — Giao diện

- [ ] `wb-tui` ratatui: chat, agent progress, diff từng hunk, token/RAM metrics.
- [ ] `wb-gui` Tauri dùng chung inference service; không load model lần hai.
- [ ] GUI chat/implementation dùng prompt separation và cùng policy services.
- [ ] Apply diff cần review/approval; có undo trạng thái phù hợp.
- [ ] `language = vi|en` tác động tất cả CLI/TUI/GUI; kiểm thử locale.

## Phase 7 — Đánh giá và phát hành

- [ ] `wb-eval`: task reproducible, test pass rate, patch validity, token/time/RAM.
- [ ] CI Linux, Windows, macOS; platform matrix có lý do skip rõ ràng.
- [ ] `cargo audit`, `cargo deny`; fuzz edit JSON parser và path normalization.
- [x] Windows x64 preview workflow builds `wb.exe` + `wb-studio.exe`, ZIP and SHA-256 checksums. LLVM 22.1.8 resolved the MSVC 14.52 bindgen issue; shared llama.cpp libraries resolved the static `cpp-httplib` linker issue; the existing logo was converted to the required ICO resource. Workflow #53314483660 passed all steps, including native build, CLI smoke test, packaging and artifact upload. The downloaded package ZIP passed integrity validation and all eight packaged SHA-256 checks passed. Real GGUF inference remains **CHƯA KIỂM CHỨNG**.
- [x] Fix WB Studio welcome-screen Open project action: it previously returned the `openDialog` function without invoking it when no project was open.
- [x] Node regression tests for the welcome dialog action and GGUF path forwarding pass in both Linux quality CI #53314483667 and Windows preview CI #53314483660.
- [ ] `wb doctor` gợi ý context/profile theo benchmark thật, không heuristic không đo.

## Lịch sử thay đổi
- [~] Tách số luồng token generation và prompt/batch evaluation; CLI, WB Studio và benchmark JSON v2 ghi nhận cấu hình đã chọn. Chưa tuyên bố tăng tốc cho tới khi có benchmark GGUF trên máy đích.
- [x] Full Phase 1 foundation quality gate #364 passed on `fbb35cb` (2027-01-02); no model-specific baseline is claimed.
- [x] Windows x64 preview workflow and first-launch/checksum guide completed. Run #53314483660 built both executables, passed CLI smoke tests, and uploaded `WBCode-Windows-x64`; the package archive and all eight internal checksums were verified after download.
- [x] Phase 0 CI validation: workflow #53136411011 on `999e973` passed all configured steps; real GGUF test remains unverified.
- [x] Audit bắt đầu trên PR #10 tại head `9326efd`; đọc README và ADR 0001–0006, xem xét các luồng inference, agent, project snapshot, CLI edit preview, workspace tools, search/skills và GUI worker.
- [x] Commit mở đầu: `32269b6` thêm `AGENTS.md` và roadmap.
