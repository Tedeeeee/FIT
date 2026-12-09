package com.fit.harness.tool.local;

import com.fit.harness.tool.Tool;
import com.fit.harness.tool.ToolDefinition;
import com.fit.harness.tool.ToolResult;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.List;
import java.util.Map;
import lombok.RequiredArgsConstructor;

/**
 * 워크스페이스 내부 파일을 읽는 로컬 도구.
 * 컨텍스트 포화를 막기 위해 최대 출력 길이를 제한한다.
 */
@RequiredArgsConstructor
public class ReadFileTool implements Tool {

    private static final int DEFAULT_MAX_CHARS = 12_000;

    private final WorkspacePathGuard pathGuard;
    private final int maxChars;

    public static ReadFileTool of(WorkspacePathGuard pathGuard) {
        return new ReadFileTool(pathGuard, DEFAULT_MAX_CHARS);
    }

    @Override
    public ToolDefinition definition() {
        return new ToolDefinition(
                "read_file",
                "워크스페이스 내 텍스트 파일 내용을 읽는다. path는 워크스페이스 기준 상대 경로 또는 내부 절대 경로여야 한다.",
                List.of("path")
        );
    }

    @Override
    public ToolResult execute(Map<String, Object> arguments) {
        Path target = pathGuard.resolveInsideWorkspace(arguments.get("path").toString());
        if (!Files.exists(target)) {
            return ToolResult.error("파일을 찾을 수 없습니다: " + target + ". list_files로 경로를 먼저 확인하세요.");
        }
        if (Files.isDirectory(target)) {
            return ToolResult.error("디렉터리는 read_file로 읽을 수 없습니다: " + target + ". list_files를 사용하세요.");
        }

        try {
            String content = Files.readString(target, StandardCharsets.UTF_8);
            if (content.length() > maxChars) {
                return ToolResult.ok(
                        content.substring(0, maxChars)
                                + "\n... [출력 생략됨: 전체 " + content.length() + "자 중 앞 " + maxChars + "자만 표시]"
                );
            }
            return ToolResult.ok(content);
        } catch (IOException e) {
            return ToolResult.error("파일 읽기 실패(" + target + "): " + e.getMessage());
        }
    }
}
