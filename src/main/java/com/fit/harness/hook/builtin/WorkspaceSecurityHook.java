package com.fit.harness.hook.builtin;

import com.fit.harness.hook.Hook;
import com.fit.harness.hook.HookContext;
import com.fit.harness.hook.HookDecision;
import com.fit.harness.hook.HookPoint;
import com.fit.harness.llm.ToolCall;
import com.fit.harness.tool.local.WorkspacePathGuard;
import java.nio.file.Path;
import java.util.List;
import java.util.Locale;
import java.util.Set;
import java.util.regex.Pattern;
import lombok.RequiredArgsConstructor;

/**
 * 워크스페이스 경로 탈출, 시크릿(.env)·훅 설정 파일 접근, 위험한 셸 명령을 실행 직전에 차단하는 PreToolUse 보안 훅.
 * WorkspacePathGuard의 실경로(toRealPath)를 검사해 Windows 8.3 짧은 이름(ENV~1, GIT~1) 우회를 방지한다.
 */
@RequiredArgsConstructor
public class WorkspaceSecurityHook implements Hook {

    private static final Set<String> FILE_TOOLS = Set.of("read_file", "write_file", "list_files");
    private static final List<Pattern> DANGEROUS_COMMAND_PATTERNS = List.of(
            Pattern.compile("(?i)\\brm\\s+-[a-z]*r[a-z]*f\\b"),
            Pattern.compile("(?i)\\brm\\s+-[a-z]*f[a-z]*r\\b"),
            Pattern.compile("(?i)remove-item\\b.*(-recurse.*-force|-force.*-recurse)"),
            Pattern.compile("(?i)git\\s+push\\b.*(--force|-f\\b)"),
            Pattern.compile("(?i)git\\s+reset\\s+--hard"),
            Pattern.compile("(?i)(^|[\\s/\\\\'\"])(\\.env(\\.|\\b)|env~\\d+)")
    );

    private final WorkspacePathGuard pathGuard;

    @Override
    public String name() {
        return "workspace-security-hook";
    }

    @Override
    public HookPoint point() {
        return HookPoint.PRE_TOOL_USE;
    }

    @Override
    public HookDecision evaluate(HookContext context) {
        ToolCall toolCall = context.toolCall();
        if (toolCall == null) {
            return HookDecision.allow();
        }
        if (FILE_TOOLS.contains(toolCall.name())) {
            return validateFileToolPath(toolCall);
        }
        if ("bash".equals(toolCall.name())) {
            return validateBashCommand(toolCall);
        }
        return HookDecision.allow();
    }

    private HookDecision validateFileToolPath(ToolCall toolCall) {
        Object rawPathObj = toolCall.arguments().get("path");
        if (rawPathObj == null || rawPathObj.toString().isBlank()) {
            return HookDecision.allow();
        }
        String rawPath = rawPathObj.toString();
        try {
            Path resolved = pathGuard.resolveInsideWorkspace(rawPath);
            if (isSensitivePath(pathGuard.workspaceRoot().relativize(resolved))) {
                return HookDecision.block("민감 파일(.env, .git/hooks, 하네스 보안 설정) 접근은 금지됩니다: " + rawPath);
            }
            return HookDecision.allow();
        } catch (SecurityException e) {
            return HookDecision.block(e.getMessage());
        }
    }

    private HookDecision validateBashCommand(ToolCall toolCall) {
        Object cmdObj = toolCall.arguments().get("command");
        if (cmdObj == null) {
            return HookDecision.allow();
        }
        String command = cmdObj.toString();
        for (Pattern pattern : DANGEROUS_COMMAND_PATTERNS) {
            if (pattern.matcher(command).find()) {
                return HookDecision.block("보안 정책상 금지된 명령 패턴이 포함되어 있습니다: " + command);
            }
        }
        return HookDecision.allow();
    }

    private boolean isSensitivePath(Path relativePath) {
        String normalized = relativePath.toString().replace('\\', '/').toLowerCase(Locale.ROOT);
        String fileName = relativePath.getFileName() == null
                ? ""
                : relativePath.getFileName().toString().toLowerCase(Locale.ROOT);
        return fileName.equals(".env")
                || fileName.startsWith(".env.")
                || normalized.startsWith(".git/hooks")
                || normalized.equals(".git/hooks");
    }
}
