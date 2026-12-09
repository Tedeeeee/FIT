package com.fit.harness.tool.local;

import java.io.IOException;
import java.nio.file.Files;
import java.nio.file.InvalidPathException;
import java.nio.file.Path;
import java.util.Objects;

/**
 * 모든 로컬 파일 도구가 등록된 워크스페이스 루트 밖으로 벗어나지 못하도록 검증하는 경로 경계 가드.
 * 존재하는 조상까지 toRealPath()로 해석한 실제 경로를 반환해 심볼릭 링크 및 Windows 8.3 짧은 파일명(ENV~1, GIT~1) 우회를 차단한다.
 */
public class WorkspacePathGuard {

    private final Path workspaceRoot;

    public WorkspacePathGuard(Path workspaceRoot) {
        Objects.requireNonNull(workspaceRoot, "workspaceRoot must not be null");
        Path normalized = workspaceRoot.toAbsolutePath().normalize();
        this.workspaceRoot = resolveRealOrNormalized(normalized);
    }

    public Path workspaceRoot() {
        return workspaceRoot;
    }

    /**
     * 입력 경로를 워크스페이스 기준 실제 경로로 해석하고, 루트 밖 탈출을 차단한다.
     */
    public Path resolveInsideWorkspace(String rawPath) {
        if (rawPath == null || rawPath.isBlank()) {
            throw new IllegalArgumentException("경로가 비어 있습니다.");
        }
        Path candidate;
        try {
            candidate = Path.of(rawPath);
        } catch (InvalidPathException e) {
            throw new SecurityException("유효하지 않은 경로 형식입니다: " + rawPath, e);
        }

        Path normalized = candidate.isAbsolute()
                ? candidate.toAbsolutePath().normalize()
                : workspaceRoot.resolve(candidate).normalize();

        if (!normalized.startsWith(workspaceRoot)) {
            throw new SecurityException("워크스페이스 밖 경로 접근이 차단되었습니다: " + rawPath);
        }

        Path canonical = canonicalizeExistingPrefix(normalized);
        if (!canonical.startsWith(workspaceRoot)) {
            throw new SecurityException("심볼릭 링크 또는 별칭을 통한 워크스페이스 밖 접근이 차단되었습니다: " + rawPath);
        }
        return canonical;
    }

    private Path canonicalizeExistingPrefix(Path normalized) {
        Path existing = findExistingAncestor(normalized);
        if (existing == null) {
            return normalized;
        }
        Path realAncestor = resolveRealOrNormalized(existing);
        if (existing.equals(normalized)) {
            return realAncestor;
        }
        Path remainder = existing.relativize(normalized);
        return realAncestor.resolve(remainder).normalize();
    }

    private Path findExistingAncestor(Path target) {
        Path current = target;
        while (current != null && !Files.exists(current)) {
            current = current.getParent();
        }
        return current;
    }

    private Path resolveRealOrNormalized(Path path) {
        try {
            return Files.exists(path) ? path.toRealPath() : path;
        } catch (IOException e) {
            return path;
        }
    }
}
