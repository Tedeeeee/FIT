package com.fit.harness.tool.local;

import com.fit.harness.tool.Tool;
import com.fit.harness.tool.ToolDefinition;
import com.fit.harness.tool.ToolResult;
import java.io.IOException;
import java.io.InputStream;
import java.io.InputStreamReader;
import java.nio.charset.StandardCharsets;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.ExecutionException;
import java.util.concurrent.Executor;
import java.util.concurrent.Executors;
import java.util.concurrent.TimeUnit;
import lombok.RequiredArgsConstructor;

/**
 * 워크스페이스 디렉터리 안에서 셸 명령을 실행하는 로컬 도구.
 * - 별도 Virtual Thread에서 stdout을 동시에 비워 OS 파이프 버퍼 데드락을 방지한다.
 * - Windows PowerShell에서는 UTF-8 출력을 강제해 한글 깨짐을 방지한다.
 * - 타임아웃 초과 시 손자 프로세스(descendants)까지 함께 강제 종료한다.
 */
@RequiredArgsConstructor
public class BashTool implements Tool {

    private static final int DEFAULT_TIMEOUT_SECONDS = 30;
    private static final int DEFAULT_MAX_OUTPUT_CHARS = 10_000;
    private static final String POWERSHELL_UTF8_PREFIX =
            "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; "
                    + "$OutputEncoding = [System.Text.Encoding]::UTF8; ";
    private static final Executor DRAIN_EXECUTOR = Executors.newVirtualThreadPerTaskExecutor();

    private final WorkspacePathGuard pathGuard;
    private final int defaultTimeoutSeconds;
    private final int maxOutputChars;

    public static BashTool of(WorkspacePathGuard pathGuard) {
        return new BashTool(pathGuard, DEFAULT_TIMEOUT_SECONDS, DEFAULT_MAX_OUTPUT_CHARS);
    }

    @Override
    public ToolDefinition definition() {
        return new ToolDefinition(
                "bash",
                "워크스페이스 디렉터리에서 셸 명령을 실행하고 종료 코드와 출력을 반환한다.",
                List.of("command")
        );
    }

    @Override
    public ToolResult execute(Map<String, Object> arguments) {
        String command = arguments.get("command").toString();
        int timeoutSeconds = parseTimeout(arguments.get("timeoutSeconds"));

        ProcessBuilder builder = new ProcessBuilder(buildShellCommand(command));
        builder.directory(pathGuard.workspaceRoot().toFile());
        builder.redirectErrorStream(true);

        try {
            Process process = builder.start();
            process.getOutputStream().close();
            CompletableFuture<String> outputFuture = CompletableFuture.supplyAsync(
                    () -> readCappedOutput(process.getInputStream()), DRAIN_EXECUTOR
            );

            boolean finished = process.waitFor(timeoutSeconds, TimeUnit.SECONDS);
            if (!finished) {
                destroyProcessTree(process);
                return ToolResult.error("명령 실행이 제한 시간(" + timeoutSeconds + "초)을 초과해 중단되었습니다.");
            }

            String output = outputFuture.get();
            int exitCode = process.exitValue();
            if (exitCode != 0) {
                return ToolResult.error("명령 실패 (exitCode=" + exitCode + ")\n" + output);
            }
            return ToolResult.ok(output);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            return ToolResult.error("명령 실행이 인터럽트되었습니다.");
        } catch (IOException | ExecutionException e) {
            return ToolResult.error("명령 실행 실패: " + e.getMessage());
        }
    }

    private String readCappedOutput(InputStream stream) {
        StringBuilder buffer = new StringBuilder();
        long totalChars = 0L;
        char[] chunk = new char[4096];
        try (InputStreamReader reader = new InputStreamReader(stream, StandardCharsets.UTF_8)) {
            int read;
            while ((read = reader.read(chunk)) != -1) {
                totalChars += read;
                int remainingCapacity = maxOutputChars - buffer.length();
                if (remainingCapacity > 0) {
                    buffer.append(chunk, 0, Math.min(read, remainingCapacity));
                }
            }
        } catch (IOException ignored) {
            // 프로세스 강제 종료 시 스트림 닫힘은 정상적인 종료 경로다.
        }
        if (totalChars > maxOutputChars) {
            buffer.append("\n... [출력 생략됨: 전체 ")
                    .append(totalChars)
                    .append("자 중 앞 ")
                    .append(maxOutputChars)
                    .append("자만 표시]");
        }
        return buffer.toString();
    }

    private void destroyProcessTree(Process process) {
        process.toHandle().descendants().forEach(ProcessHandle::destroyForcibly);
        process.destroyForcibly();
    }

    private List<String> buildShellCommand(String command) {
        boolean isWindows = System.getProperty("os.name", "")
                .toLowerCase(Locale.ROOT)
                .contains("win");
        if (isWindows) {
            return List.of("powershell.exe", "-NoProfile", "-Command", POWERSHELL_UTF8_PREFIX + command);
        }
        return List.of("bash", "-lc", command);
    }

    private int parseTimeout(Object raw) {
        if (raw == null) {
            return defaultTimeoutSeconds;
        }
        try {
            int parsed = Integer.parseInt(raw.toString());
            return parsed > 0 ? parsed : defaultTimeoutSeconds;
        } catch (NumberFormatException e) {
            return defaultTimeoutSeconds;
        }
    }
}
