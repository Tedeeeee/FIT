package com.fit.harness.cli;

import static org.assertj.core.api.Assertions.assertThat;

import java.nio.file.Files;
import java.nio.file.Path;
import java.time.Duration;
import java.time.Instant;
import java.util.Optional;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import org.junit.jupiter.api.DisplayName;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.condition.EnabledOnOs;
import org.junit.jupiter.api.condition.OS;
import org.junit.jupiter.api.io.TempDir;

/**
 * CliProcessRunner가 실제 자식 프로세스를 실행하는 도중 취소 신호를 받았을 때의 정리 동작을 검증한다.
 * - 제한 시간(60초)을 기다리지 않고 즉시 예외로 종료되는지
 * - CLI가 띄운 손자 프로세스까지 함께 종료되는지
 */
@DisplayName("구독 CLI 프로세스 실행기(CliProcessRunner) 취소 테스트")
class CliProcessRunnerTest {

    @Test
    @EnabledOnOs(OS.WINDOWS)
    @DisplayName("실행 중 취소 신호가 오면 제한 시간을 기다리지 않고 CLI 프로세스와 손자 프로세스를 즉시 정리한다")
    void cancelDestroysProcessTreeWithoutWaitingForTimeout(@TempDir Path tempDir) throws Exception {
        Path slowCli = tempDir.resolve("slow-cli.cmd");
        Files.writeString(slowCli, "@ping -n 60 127.0.0.1 >nul\r\n");
        AtomicBoolean cancel = new AtomicBoolean(false);
        CliProcessRunner runner = new CliProcessRunner(
                CliVendor.AGY, slowCli.toString(), null, tempDir, Duration.ofSeconds(60),
                cancel::get, CliStreamParser.create()
        );

        CompletableFuture<RuntimeException> outcome = CompletableFuture.supplyAsync(() -> {
            try {
                runner.executePrompt("오래 걸리는 작업");
                return null;
            } catch (RuntimeException e) {
                return e;
            }
        });

        ProcessHandle grandchild = awaitDescendant("ping");
        Instant cancelledAt = Instant.now();
        cancel.set(true);
        RuntimeException thrown = outcome.get(10, TimeUnit.SECONDS);
        Duration elapsed = Duration.between(cancelledAt, Instant.now());

        assertThat(thrown).isInstanceOf(IllegalStateException.class).hasMessageContaining("취소");
        assertThat(elapsed).isLessThan(Duration.ofSeconds(3));
        grandchild.onExit().get(5, TimeUnit.SECONDS);
        assertThat(grandchild.isAlive()).isFalse();
    }

    private ProcessHandle awaitDescendant(String commandKeyword) throws InterruptedException {
        Instant deadline = Instant.now().plusSeconds(5);
        while (Instant.now().isBefore(deadline)) {
            Optional<ProcessHandle> found = ProcessHandle.current().descendants()
                    .filter(p -> p.info().command()
                            .map(c -> c.toLowerCase().contains(commandKeyword))
                            .orElse(false))
                    .findFirst();
            if (found.isPresent()) {
                return found.get();
            }
            Thread.sleep(50);
        }
        throw new AssertionError("'" + commandKeyword + "' 손자 프로세스가 5초 안에 시작되지 않았습니다.");
    }
}
