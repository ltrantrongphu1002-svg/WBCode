# WB Code — Roadmap triển khai

**Nhánh:** `feat/studio-ui-skills`  
**Điểm bắt đầu audit:** `9326efda32945d62b81940f9e03a42c7974e20d8`  
**Main tại thời điểm audit:** `21e8ed92b7f601f66e80923b2942a0d41507a81a`  
**Trạng thái tổng:** Phase 0 — đang thực hiện; chưa phase nào được chứng nhận hoàn tất ở nhánh hiện tại.

> Trạng thái chỉ được chuyển sang hoàn tất sau khi mã và test tương ứng đã chạy xanh. Test unit không nạp GGUF không chứng minh inference thật hoạt động. Nếu thiếu model hoặc nền tảng kiểm thử, ghi **CHƯA KIỂM CHỨNG**.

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
- [ ] UTF-8 streaming: reserve đủ dung lượng cho từng chunk và flush; byte invalid/incomplete phải được thay U+FFFD, không hủy cả completion.
- [ ] Regression test UTF-8 tiếng Việt + emoji bị chia qua nhiều token; test invalid sequence và flush tail.
- [ ] Chat template: dùng template GGUF metadata; có override `--chat-template`; system/user tách riêng; xác minh BOS chỉ một lần.
- [ ] User/source content được tokenize ở chế độ plaintext để chuỗi special-token trong repo không trở thành control token.
- [ ] Edit preview: unified diff theo hunk; diff dài phải được phân trang đầy đủ; không cho APPLY khi chưa hiển thị đủ.
- [ ] Lọc ANSI, C0/C1 control và bidi control khi in dữ liệu không tin cậy ra terminal.
- [ ] Auto context: chọn context tối đa <= training context nhưng phải vừa memory budget và RAM còn lại; context tường minh tiếp tục được kiểm tra.
- [ ] CI: bỏ `cargo generate-lockfile`, bỏ commit/push lockfile tự động và artifact lock không cần thiết; permissions tối thiểu read; pin action bằng commit SHA.
- [ ] Sửa lỗi Clippy đã quan sát trong `wb-search` trước khi dùng CI xanh làm gate.

### P0 — kiểm chứng kiến trúc inference
- [ ] Tách inference sau trait nhỏ để agent loop test được bằng backend giả, không phụ thuộc model.
- [ ] Test agent workflow với backend giả cho 1–5 role, lỗi giữa chừng, callback/stream.
- [ ] Integration test model thật chỉ bật khi có `WB_TEST_MODEL`; không tải model trong CI.
- [ ] `cargo fmt`, single-model check, Clippy, workspace tests, cargo audit và smoke/GUI checks xanh.
- [ ] Chạy `wb run` và `wb code --edit` với model thật nếu có; thiếu model: **CHƯA KIỂM CHỨNG**.

**Ghi chú audit ban đầu**
- Source `wb-llm` hiện gọi `decode_to_string` với `String::new()`; kiểm tra `OutputFull` và lỗi UTF-8 có thể làm dừng generation. Chưa chạy model thật ở lần audit này.
- `generate` hiện tokenize raw prompt bằng `AddBos::Always`; chưa dùng chat template. User/source content và control-token boundary cần tách đúng.
- `print_prepared_diff` hiện in old/new content tuần tự với giới hạn chung; không phải unified diff và có thể che mất thay đổi trong file dài.
- Auto context hiện đặt bằng `n_ctx_train`, trong khi ước lượng KV cache được tính sau đó; chưa chọn context theo budget.
- CI hiện cấp `contents: write`, chạy `cargo generate-lockfile`, upload và tự commit/push lockfile. Cần chuyển thành build tái lập, quyền read.
- Run #51940601277 ở head bắt đầu: Clippy fail (unused binding và filter/next_back lint trong `wb-search`). Các bước sau lint chưa được chứng minh xanh trên head này.
- Đã đọc README và ADR 0001–0006. Các crate memory/safety/MCP/browser/eval/TUI còn scaffold; chưa được coi là implement xong.
- Không thêm dependency cho chat template: đã xác định llama-cpp-4 0.9.0 có API chat-template trong dependency hiện hữu; vẫn cần đối chiếu docs/source API chính xác ngay trước khi code.

## Phase 1 — Hiệu năng có số đo (chỉ bắt đầu khi Phase 0 xanh)

- [ ] Viết benchmark tái lập trước tối ưu: model load, TTFT, prefill tok/s, decode tok/s, peak RSS.
- [ ] Ghi baseline trong `docs/benchmarks.md` (model SHA, quantization, context, seed, CPU/GPU, OS, Rust version).
- [ ] Một inference thread sở hữu model và context lâu dài, request qua channel; không self-referential struct.
- [ ] KV/prefix reuse; đưa static system policy và source prefix lên trước, role-specific/user suffix sau.
- [ ] Tách threads và threads_batch; đo n_batch/n_ubatch, mmap, flash attention, KV types khi API hỗ trợ.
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
- [ ] Binary release/checksum/install guide; no automatic model download.
- [ ] `wb doctor` gợi ý context/profile theo benchmark thật, không heuristic không đo.

## Lịch sử thay đổi
- [x] Audit bắt đầu trên PR #10 tại head `9326efd`; đọc README và ADR 0001–0006, xem xét các luồng inference, agent, project snapshot, CLI edit preview, workspace tools, search/skills và GUI worker.
- [ ] Commit mở đầu: thêm `AGENTS.md` và roadmap này.
