package com.fit.harness.tool.local;

import com.fit.harness.tool.Tool;
import com.fit.harness.tool.ToolDefinition;
import com.fit.harness.tool.ToolResult;
import java.io.IOException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.stream.Stream;
import lombok.RequiredArgsConstructor;

/**
 * 워크스페이스 내부 파일 목록을 조회하는 읽기 전용 도구.
 */
@RequiredArgsConstructor
public class ListFilesTool implements Tool {

    private static final int DEFAULT_MAX_DEPTH = 3;
    private static final int DEFAULT_MAX_ENTRIES = 200;
    private static final Set<String> IGNORED_DIRS = Set.of(".git", ".gradle", "build", "node_modules", ".idea");

    private final WorkspacePathGuard pathGuard;

    @Override
    public ToolDefinition definition() {
        return new ToolDefinition(
                "list_files",
                "워크스페이스 내 파일 목록을 최대 깊이(기본 3)까지 조회한다. path를 생략하면 워크스페이스 루트를 조회한다.",
                List.of()
        );
    }

    @Override
    public ToolResult execute(Map<String, Object> arguments) {
        String rawPath = arguments.get("path") == null || arguments.get("path").toString().isBlank()
                ? "."
                : arguments.get("path").toString();
        int maxDepth = parsePositiveInt(arguments.get("maxDepth"), DEFAULT_MAX_DEPTH);

        Path target = pathGuard.resolveInsideWorkspace(rawPath);
        if (!Files.exists(target) || !Files.isDirectory(target)) {
            return ToolResult.error("유효한 디렉터리가 아닙니다: " + rawPath);
        }

        try (Stream<Path> walk = Files.walk(target, maxDepth)) {
            List<String> entries = walk
                    .filter(p -> !p.equals(target))
                    .filter(p -> !isInsideIgnoredDir(target.relativize(p)))
                    .sorted()
                    .limit(DEFAULT_MAX_ENTRIES)
                    .map(p -> formatEntry(pathGuard.workspaceRoot(), p))
                    .toList();

            if (entries.isEmpty()) {
                return ToolResult.ok("(비어 있는 디렉터리)");
            }
            return ToolResult.ok(String.join("\n", entries));
        } catch (IOException e) {
            return ToolResult.error("디렉터리 목록 조회 실패: " + e.getMessage());
        }
    }

    private boolean isInsideIgnoredDir(Path relative) {
        for (Path part : relative) {
            if (IGNORED_DIRS.contains(part.toString())) {
                return true;
            }
        }
        return false;
    }

    private String formatEntry(Path root, Path path) {
        String rel = root.relativize(path).toString().replace('\\', '/');
        return Files.isDirectory(path) ? rel + "/" : rel;
    }

    private int parsePositiveInt(Object raw, int defaultValue) {
        if (raw == null) {
            return defaultValue;
        }
        try {
            int parsed = Integer.parseInt(raw.toString());
            return parsed > 0 ? parsed : defaultValue;
        } catch (NumberFormatException e) {
            return defaultValue;
        }
    }
}
