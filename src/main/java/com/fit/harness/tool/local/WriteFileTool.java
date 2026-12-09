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
 * 워크스페이스 내부에 파일을 생성하거나 덮어쓰는 로컬 도구.
 */
@RequiredArgsConstructor
public class WriteFileTool implements Tool {

    private final WorkspacePathGuard pathGuard;

    @Override
    public ToolDefinition definition() {
        return new ToolDefinition(
                "write_file",
                "워크스페이스 내 파일에 텍스트를 저장한다. 상위 디렉터리가 없으면 자동 생성한다.",
                List.of("path", "content")
        );
    }

    @Override
    public ToolResult execute(Map<String, Object> arguments) {
        Path target = pathGuard.resolveInsideWorkspace(arguments.get("path").toString());
        String content = arguments.get("content").toString();

        try {
            Path parent = target.getParent();
            if (parent != null) {
                Files.createDirectories(parent);
            }
            Files.writeString(target, content, StandardCharsets.UTF_8);
            Path relative = pathGuard.workspaceRoot().relativize(target);
            return ToolResult.ok("파일 저장 완료: " + relative + " (" + content.length() + "자)");
        } catch (IOException e) {
            return ToolResult.error("파일 저장 실패(" + target + "): " + e.getMessage());
        }
    }
}
