package com.fit.harness.tool.local;

import static org.assertj.core.api.Assertions.assertThat;
import static org.assertj.core.api.Assertions.assertThatThrownBy;

import com.fit.harness.hook.HookContext;
import com.fit.harness.hook.HookDecision;
import com.fit.harness.hook.builtin.WorkspaceSecurityHook;
import com.fit.harness.llm.ToolCall;
import com.fit.harness.tool.ToolResult;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.Locale;
import java.util.Map;
import org.junit.jupiter.api.DisplayName;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;

/**
 * 실제 임시 디렉터리(@TempDir)에서 로컬 도구 4종(read_file, write_file, list_files, bash)과
 * 워크스페이스 경로 가드·보안 PreToolUse 훅(WorkspaceSecurityHook)의 실제 동작을 검증한다.
 * - 대용량 출력(200KB) 파이프 데드락 회귀 검증
 * - Windows PowerShell 한글 UTF-8 출력 검증
 * - BashTool 타임아웃 중단 검증
 * - Windows 8.3 짧은 파일명(ENV~1, GIT~1)을 통한 .env/.git/hooks 우회 차단 검증
 */
@DisplayName("로컬 도구 4종 및 워크스페이스 보안 훅 실제 파일 테스트")
class LocalToolsAndSecurityHookTest {

    @TempDir
    Path tempDir;

    @Test
    @DisplayName("write_file로 중첩 폴더에 파일을 쓰고 read_file과 list_files로 정상 조회한다")
    void writeReadAndListFilesInsideWorkspace() throws Exception {
        WorkspacePathGuard guard = new WorkspacePathGuard(tempDir);
        WriteFileTool writeTool = new WriteFileTool(guard);
        ReadFileTool readTool = new ReadFileTool(guard, 20);
        ListFilesTool listTool = new ListFilesTool(guard);

        Files.createDirectories(tempDir.resolve(".git"));
        Files.writeString(tempDir.resolve(".git/HEAD"), "ref: refs/heads/main");

        ToolResult writeResult = writeTool.execute(Map.of(
                "path", "src/hello.txt",
                "content", "0123456789abcdefghijEXTRA"
        ));
        assertThat(writeResult.isError()).isFalse();
        assertThat(Files.exists(tempDir.resolve("src/hello.txt"))).isTrue();

        ToolResult readResult = readTool.execute(Map.of("path", "src/hello.txt"));
        assertThat(readResult.isError()).isFalse();
        assertThat(readResult.output()).startsWith("0123456789abcdefghij").contains("출력 생략됨");

        ToolResult listResult = listTool.execute(Map.of());
        assertThat(listResult.isError()).isFalse();
        assertThat(listResult.output()).contains("src/hello.txt").doesNotContain(".git");
    }

    @Test
    @DisplayName("WorkspacePathGuard는 ../ 상대 경로 탈출과 워크스페이스 외부 절대 경로를 차단한다")
    void pathGuardBlocksEscapeAttempts() {
        WorkspacePathGuard guard = new WorkspacePathGuard(tempDir);
        Path outside = tempDir.getParent().resolve("outside-secret.txt");

        assertThatThrownBy(() -> guard.resolveInsideWorkspace("../outside-secret.txt"))
                .isInstanceOf(SecurityException.class)
                .hasMessageContaining("워크스페이스 밖");

        assertThatThrownBy(() -> guard.resolveInsideWorkspace(outside.toString()))
                .isInstanceOf(SecurityException.class)
                .hasMessageContaining("워크스페이스 밖");
    }

    @Test
    @DisplayName("WorkspaceSecurityHook은 .env, .git/hooks, Windows 8.3 짧은 이름 우회, 위험 명령을 차단한다")
    void securityHookBlocksSensitivePathsShortNamesAndDangerousCommands() throws Exception {
        Files.writeString(tempDir.resolve(".env"), "SECRET=1", StandardCharsets.UTF_8);
        Files.createDirectories(tempDir.resolve(".git/hooks"));

        WorkspacePathGuard guard = new WorkspacePathGuard(tempDir);
        WorkspaceSecurityHook hook = new WorkspaceSecurityHook(guard);

        assertThat(hook.evaluate(HookContext.preToolUse(
                "s1", new ToolCall("c1", "read_file", Map.of("path", ".env"))
        ))).isInstanceOf(HookDecision.Block.class);

        assertThat(hook.evaluate(HookContext.preToolUse(
                "s1", new ToolCall("c2", "write_file", Map.of("path", ".git/hooks/pre-commit", "content", "x"))
        ))).isInstanceOf(HookDecision.Block.class);

        // Windows에서 실제 8.3 짧은 이름(ENV~1, GIT~1)이 생성된 경우에도 실경로로 풀려 차단되어야 한다
        if (isWindows() && Files.exists(tempDir.resolve("ENV~1"))) {
            assertThat(hook.evaluate(HookContext.preToolUse(
                    "s1", new ToolCall("c-short-env", "read_file", Map.of("path", "ENV~1"))
            ))).isInstanceOf(HookDecision.Block.class);
        }
        if (isWindows() && Files.exists(tempDir.resolve("GIT~1"))) {
            assertThat(hook.evaluate(HookContext.preToolUse(
                    "s1", new ToolCall("c-short-git", "write_file", Map.of("path", "GIT~1/hooks/pre-commit", "content", "x"))
            ))).isInstanceOf(HookDecision.Block.class);
        }

        assertThat(hook.evaluate(HookContext.preToolUse(
                "s1", new ToolCall("c3", "read_file", Map.of("path", "../../etc/passwd"))
        ))).isInstanceOf(HookDecision.Block.class);

        assertThat(hook.evaluate(HookContext.preToolUse(
                "s1", new ToolCall("c4", "bash", Map.of("command", "git push --force origin main"))
        ))).isInstanceOf(HookDecision.Block.class);

        assertThat(hook.evaluate(HookContext.preToolUse(
                "s1", new ToolCall("c5", "bash", Map.of("command", "Remove-Item -Force -Recurse ./src"))
        ))).isInstanceOf(HookDecision.Block.class);

        assertThat(hook.evaluate(HookContext.preToolUse(
                "s1", new ToolCall("c6", "read_file", Map.of("path", "README.md"))
        ))).isInstanceOf(HookDecision.Allow.class);
    }

    @Test
    @DisplayName("BashTool은 한글 출력이 깨지지 않고, 0이 아닌 종료 코드를 오류로 반환한다")
    void bashToolPreservesKoreanOutputAndReportsNonZeroExit() {
        WorkspacePathGuard guard = new WorkspacePathGuard(tempDir);
        BashTool bashTool = BashTool.of(guard);

        ToolResult ok = bashTool.execute(Map.of("command", "Write-Output '한글출력_FIT_OK'"));
        assertThat(ok.isError()).isFalse();
        assertThat(ok.output()).contains("한글출력_FIT_OK");

        ToolResult fail = bashTool.execute(Map.of("command", "exit 7"));
        assertThat(fail.isError()).isTrue();
        assertThat(fail.output()).contains("exitCode=7");
    }

    @Test
    @DisplayName("BashTool은 200KB 대용량 출력에서도 파이프 데드락 없이 완료되며 최대 길이로 생략 표시한다")
    void bashToolHandles200KbOutputWithoutPipeDeadlock() {
        WorkspacePathGuard guard = new WorkspacePathGuard(tempDir);
        BashTool bashTool = new BashTool(guard, 10, 500);

        String bigCmd = isWindows() ? "'x' * 200000" : "python3 -c \"print('x'*200000)\"";
        ToolResult result = bashTool.execute(Map.of("command", bigCmd));

        assertThat(result.isError()).isFalse();
        assertThat(result.output()).startsWith("xxxxx").contains("출력 생략됨");
    }

    @Test
    @DisplayName("BashTool은 제한 시간을 초과한 명령을 강제 종료하고 타임아웃 오류를 반환한다")
    void bashToolStopsCommandExceedingTimeout() {
        WorkspacePathGuard guard = new WorkspacePathGuard(tempDir);
        BashTool bashTool = new BashTool(guard, 5, 1000);

        String sleepCmd = isWindows() ? "Start-Sleep -Seconds 10" : "sleep 10";
        ToolResult result = bashTool.execute(Map.of("command", sleepCmd, "timeoutSeconds", 1));

        assertThat(result.isError()).isTrue();
        assertThat(result.output()).contains("제한 시간(1초)을 초과");
    }

    private static boolean isWindows() {
        return System.getProperty("os.name", "").toLowerCase(Locale.ROOT).contains("win");
    }
}
