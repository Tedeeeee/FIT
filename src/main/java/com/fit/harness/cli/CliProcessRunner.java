package com.fit.harness.cli;

import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.time.Duration;
import java.util.ArrayList;
import java.util.List;
import java.util.Objects;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.ExecutionException;
import java.util.concurrent.Executor;
import java.util.concurrent.Executors;
import java.util.concurrent.TimeUnit;
import java.util.function.BooleanSupplier;
import lombok.RequiredArgsConstructor;

/**
 * 로컬에 구독 로그인된 에이전트 CLI(claude / agy / codex)를 비대화형 JSON 스트림 모드로 실행한다.
 * - 모든 벤더에서 프롬프트를 argv가 아닌 UTF-8 stdin으로 전달해 Windows argv 인젝션과 32KB 명령줄 한도를 원천 차단한다.
 * - 별도 Virtual Thread에서 stdout을 동시에 읽어 파이프 버퍼 데드락을 방지하고, 타임아웃 시 손자 프로세스까지 정리한다.
 * - Claude CLI의 내장 도구는 항상 꺼서(--tools "") FIT 보안 훅 우회를 막는다.
 *   agy는 끄기 옵션이 없어 --settings 잠금 파일(strict + deny 규칙)로 막는다.
 *   codex는 셸 도구 기능 플래그를 끄고 read-only 샌드박스로 실행한다.
 *   Worktree 격리(마일스톤 3)가 생기기 전까지는 켜는 경로 자체를 두지 않는다.
 * - 취소 신호(cancelRequested)를 짧은 간격으로 확인해 제한 시간을 기다리지 않고 프로세스 트리를 즉시 정리한다.
 */
@RequiredArgsConstructor
public class CliProcessRunner {

    private static final Executor DRAIN_EXECUTOR = Executors.newVirtualThreadPerTaskExecutor();
    private static final long CANCEL_POLL_MILLIS = 200L;

    /**
     * agy 내장 도구 잠금 설정. agy에는 Claude의 --tools "" 같은 끄기 옵션이 없어서
     * 승인 불가 도구를 자동 거부하는 strict 모드 + 셸·파일 읽기/쓰기·MCP·URL 읽기 deny 규칙으로 막는다.
     * Windows ProcessBuilder가 인자 속 큰따옴표를 보존하지 못하므로 JSON은 임시 파일 경로로 넘긴다.
     */
    static final String AGY_LOCKDOWN_SETTINGS = """
            {"toolPermission":"strict","permissions":{"deny":["command(*)","read_file(*)","write_file(*)","mcp(*)","read_url(*)"]}}
            """;

    /**
     * codex에서 끄는 기능 플래그. 셸 도구(shell_tool, unified_exec)를 아예 제공하지 않고,
     * ChatGPT 커넥터(apps)·플러그인·브라우저·컴퓨터 조작·이미지 생성도 끈다.
     * read-only 샌드박스와 --ignore-user-config(개인 MCP·모델 설정 무시)를 함께 쓴다.
     * 웹 검색은 기능 플래그가 아니라 설정값이라 -c web_search=disabled로 따로 끈다 (gpt-5.6-terra가 스스로 검색함).
     */
    static final List<String> CODEX_DISABLED_FEATURES = List.of(
            "shell_tool", "unified_exec", "apps", "plugins", "browser_use", "computer_use", "image_generation"
    );

    private final CliVendor vendor;
    private final String executable;
    private final String model;
    private final Path workingDirectory;
    private final Duration timeout;
    private final BooleanSupplier cancelRequested;
    private final CliStreamParser parser;

    public CliExecutionResult executePrompt(String prompt) {
        Path agySettingsFile = null;
        try {
            agySettingsFile = vendor == CliVendor.AGY ? writeAgyLockdownSettings() : null;
            return runProcess(buildCommand(agySettingsFile), prompt);
        } catch (IOException e) {
            throw new IllegalStateException(vendor + " CLI 실행 준비 실패: " + e.getMessage(), e);
        } finally {
            deleteQuietly(agySettingsFile);
        }
    }

    private CliExecutionResult runProcess(List<String> command, String prompt) {
        ProcessBuilder builder = new ProcessBuilder(command);
        if (workingDirectory != null) {
            builder.directory(workingDirectory.toFile());
        }
        builder.redirectErrorStream(true);

        try {
            Process process = builder.start();
            CompletableFuture<String> stdoutFuture = CompletableFuture.supplyAsync(
                    () -> readAllUtf8(process.getInputStream()), DRAIN_EXECUTOR
            );
            writeStdinAndClose(process, prompt);
            awaitExitOrDestroy(process);

            String stdout = stdoutFuture.get();
            return parser.parse(vendor, stdout.lines().toList(), process.exitValue());
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new IllegalStateException(vendor + " CLI 실행이 인터럽트되었습니다.", e);
        } catch (IOException | ExecutionException e) {
            throw new IllegalStateException(vendor + " CLI 프로세스 실행 실패: " + e.getMessage(), e);
        }
    }

    List<String> buildCommand(Path agySettingsFile) {
        List<String> cmd = new ArrayList<>();
        cmd.add(executable);
        switch (vendor) {
            case CLAUDE -> addClaudeArgs(cmd);
            case AGY -> addAgyArgs(cmd, agySettingsFile);
            case CODEX -> addCodexArgs(cmd);
        }
        return cmd;
    }

    private void addClaudeArgs(List<String> cmd) {
        cmd.addAll(List.of("-p", "--output-format", "stream-json", "--verbose", "--no-session-persistence"));
        cmd.addAll(List.of("--tools", ""));
        addModel(cmd, "--model");
    }

    private void addAgyArgs(List<String> cmd, Path agySettingsFile) {
        cmd.addAll(List.of("--input-format", "text", "--output-format", "stream-json"));
        cmd.add("--settings");
        cmd.add(Objects.requireNonNull(agySettingsFile, "agy 잠금 설정 파일이 필요합니다.").toString());
        addModel(cmd, "--model");
        cmd.addAll(List.of("--print-timeout", timeout.toSeconds() + "s"));
    }

    private void addCodexArgs(List<String> cmd) {
        cmd.addAll(List.of("exec", "--json", "--ephemeral", "--skip-git-repo-check", "--ignore-user-config"));
        cmd.addAll(List.of("--sandbox", "read-only"));
        for (String feature : CODEX_DISABLED_FEATURES) {
            cmd.addAll(List.of("--disable", feature));
        }
        cmd.addAll(List.of("-c", "web_search=disabled"));
        addModel(cmd, "-m");
        cmd.add("-");
    }

    private void addModel(List<String> cmd, String flag) {
        if (model != null && !model.isBlank()) {
            cmd.add(flag);
            cmd.add(model);
        }
    }

    private Path writeAgyLockdownSettings() throws IOException {
        Path file = Files.createTempFile("fit-agy-lockdown-", ".json");
        Files.writeString(file, AGY_LOCKDOWN_SETTINGS, StandardCharsets.UTF_8);
        return file;
    }

    private void deleteQuietly(Path file) {
        if (file == null) {
            return;
        }
        try {
            Files.deleteIfExists(file);
        } catch (IOException e) {
            file.toFile().deleteOnExit();
        }
    }

    private void awaitExitOrDestroy(Process process) throws InterruptedException {
        long deadline = System.nanoTime() + timeout.toNanos();
        while (!process.waitFor(CANCEL_POLL_MILLIS, TimeUnit.MILLISECONDS)) {
            if (isCancelRequested()) {
                destroyProcessTree(process);
                throw new IllegalStateException(vendor + " CLI 실행이 사용자 요청으로 취소되었습니다.");
            }
            if (System.nanoTime() - deadline >= 0) {
                destroyProcessTree(process);
                throw new IllegalStateException(vendor + " CLI 실행이 제한 시간(" + timeout.toSeconds() + "초)을 초과했습니다.");
            }
        }
    }

    private boolean isCancelRequested() {
        return cancelRequested != null && cancelRequested.getAsBoolean();
    }

    private void writeStdinAndClose(Process process, String prompt) throws IOException {
        try (OutputStream stdin = process.getOutputStream()) {
            if (prompt != null) {
                stdin.write(prompt.getBytes(StandardCharsets.UTF_8));
                if (!prompt.endsWith("\n")) {
                    stdin.write('\n');
                }
                stdin.flush();
            }
        }
    }

    private String readAllUtf8(InputStream stream) {
        try (stream) {
            return new String(stream.readAllBytes(), StandardCharsets.UTF_8);
        } catch (IOException e) {
            return "";
        }
    }

    private void destroyProcessTree(Process process) {
        process.toHandle().descendants().forEach(ProcessHandle::destroyForcibly);
        process.destroyForcibly();
    }
}
