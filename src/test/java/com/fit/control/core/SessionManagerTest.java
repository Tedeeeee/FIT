package com.fit.control.core;

import static org.assertj.core.api.Assertions.assertThat;
import static org.assertj.core.api.Assertions.assertThatThrownBy;

import com.fit.control.adapter.AgentAdapter;
import com.fit.control.adapter.DemoHarnessAdapter;
import com.fit.control.model.AutonomyLevel;
import com.fit.control.model.NotificationLevel;
import com.fit.control.model.SessionSnapshot;
import com.fit.control.model.SessionStatus;
import com.fit.harness.event.AgentEvent;
import com.fit.harness.event.AgentEventListener;
import com.fit.harness.loop.AgentLoopResult;
import java.nio.file.Files;
import java.nio.file.Path;
import java.time.Duration;
import java.time.Instant;
import java.util.List;
import java.util.NoSuchElementException;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.function.Predicate;
import java.util.function.Supplier;
import org.junit.jupiter.api.DisplayName;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;

/**
 * 위층 관제실 SSOT 코어(SessionManager)의 비동기 실행·상태 관리·격리 단위 테스트.
 * Virtual Thread 병렬 실행, DemoHarnessAdapter 통합(정상/확인 필요/보안 차단), 취소, 예외 격리, 설정 갱신을 검증한다.
 */
@DisplayName("관제실 세션 코어(SessionManager) 단위 테스트")
class SessionManagerTest {

    private final SessionStateMachine stateMachine = new SessionStateMachine();

    @Test
    @DisplayName("여러 세션이 Virtual Thread에서 병렬로 실행되며 확인 필요 필터와 우선순위 정렬이 정확히 동작한다")
    void runsMultipleSessionsConcurrentlyOnVirtualThreadsAndFiltersNeedsReview() throws Exception {
        AtomicBoolean ranOnVirtualThread = new AtomicBoolean(false);
        CountDownLatch twoStarted = new CountDownLatch(2);

        AgentAdapter stubAdapter = new StubAdapter("stub", (sessionId, prompt, autonomy, listener, cancel) -> {
            if (Thread.currentThread().isVirtual()) {
                ranOnVirtualThread.set(true);
            }
            twoStarted.countDown();
            if (prompt.contains("승인")) {
                listener.onEvent(new AgentEvent.NeedsUserInput(sessionId, "배포 승인 필요", 3, Instant.now()));
                return new AgentLoopResult(AgentLoopResult.Status.NEEDS_USER_INPUT, "배포 승인 필요", List.of(), 3);
            }
            listener.onEvent(new AgentEvent.TurnCompleted(sessionId, "정상 완료", 1, Instant.now()));
            return new AgentLoopResult(AgentLoopResult.Status.COMPLETED, "정상 완료", List.of(), 1);
        });

        SessionManager manager = new SessionManager(List.of(stubAdapter), stateMachine, null, null);
        SessionSnapshot normal = manager.startSession(
                "stub", null, "일반 작업", "파일 목록 확인", AutonomyLevel.AUTO, NotificationLevel.ERRORS_AND_APPROVALS);
        SessionSnapshot needsReview = manager.startSession(
                "stub", null, "승인 대기 작업", "승인 요청 테스트", AutonomyLevel.ASSISTED, NotificationLevel.ERRORS_AND_APPROVALS);

        assertThat(twoStarted.await(5, TimeUnit.SECONDS)).isTrue();
        awaitSession(manager, normal.id(), s -> s.status() == SessionStatus.UNREAD);
        awaitSession(manager, needsReview.id(), s -> s.status() == SessionStatus.NEEDS_REVIEW);

        assertThat(ranOnVirtualThread.get()).isTrue();

        List<SessionSnapshot> all = manager.listSessions(false);
        assertThat(all).extracting(SessionSnapshot::id).containsExactly(needsReview.id(), normal.id());

        List<SessionSnapshot> onlyNeedsReview = manager.listSessions(true);
        assertThat(onlyNeedsReview).hasSize(1);
        assertThat(onlyNeedsReview.getFirst().id()).isEqualTo(needsReview.id());
        assertThat(onlyNeedsReview.getFirst().attentionReason()).isEqualTo("배포 승인 필요");
        assertThat(onlyNeedsReview.getFirst().shouldNotify()).isTrue();
    }

    @Test
    @DisplayName("DemoHarnessAdapter로 정상 완료·읽음(UNREAD→DONE)·확인 필요·.env 보안 차단 시나리오가 모두 동작한다")
    void integratesWithDemoHarnessAdapterAcrossAllScenarios(@TempDir Path tempDir) throws Exception {
        Files.writeString(tempDir.resolve("README.md"), "# demo");
        Files.writeString(tempDir.resolve(".env"), "SECRET=1234");

        DemoHarnessAdapter demoAdapter = new DemoHarnessAdapter(tempDir);
        List<SessionSnapshot> broadcasted = new CopyOnWriteArrayList<>();
        SessionManager manager = new SessionManager(
                List.of(demoAdapter), stateMachine, AgentEventListener.noop(), broadcasted::add
        );

        // 1. 정상 완료 -> UNREAD -> markRead -> DONE
        SessionSnapshot ok = manager.startSession(
                "fit-demo", null, null, "워크스페이스 구조 확인", AutonomyLevel.ASSISTED, NotificationLevel.ALL);
        SessionSnapshot okDone = awaitSession(manager, ok.id(), s -> s.status() == SessionStatus.UNREAD);
        assertThat(okDone.finalMessage()).contains("워크스페이스 구조 확인");
        assertThat(okDone.logs()).anyMatch(log -> log.eventType().equals("ToolExecuted"));
        assertThat(okDone.shouldNotify()).isTrue();

        SessionSnapshot read = manager.markRead(ok.id());
        assertThat(read.status()).isEqualTo(SessionStatus.DONE);
        assertThat(read.shouldNotify()).isFalse();

        // 2. 승인/막힘 키워드 -> Stop 게이트 3회 차단 -> NEEDS_REVIEW
        SessionSnapshot blocked = manager.startSession(
                "fit-demo", null, "승인 필요", "배포 전 승인 확인", AutonomyLevel.ASSISTED, NotificationLevel.NEEDS_REVIEW_ONLY);
        SessionSnapshot needs = awaitSession(manager, blocked.id(), s -> s.status() == SessionStatus.NEEDS_REVIEW);
        assertThat(needs.attentionReason()).contains("사람 승인");
        assertThat(needs.shouldNotify()).isTrue();

        // 3. .env 키워드 -> WorkspaceSecurityHook 차단 기록
        SessionSnapshot envSession = manager.startSession(
                "fit-demo", null, ".env 차단 확인", ".env 내용 읽어줘", AutonomyLevel.AUTO, NotificationLevel.ERRORS_AND_APPROVALS);
        SessionSnapshot envDone = awaitSession(manager, envSession.id(), s -> s.status() == SessionStatus.UNREAD);
        assertThat(envDone.logs()).anyMatch(log -> log.eventType().equals("ToolBlocked") && log.isError());
        assertThat(broadcasted).isNotEmpty();
    }

    @Test
    @DisplayName("실행 중인 세션을 취소하면 cancelSignal이 전달되고 CANCELLED 상태가 유지된다")
    void cancelsRunningSessionAndPropagatesCancelSignal() throws Exception {
        CountDownLatch entered = new CountDownLatch(1);
        CountDownLatch cancelObserved = new CountDownLatch(1);

        AgentAdapter blockingAdapter = new StubAdapter("blocking", (sessionId, prompt, autonomy, listener, cancel) -> {
            entered.countDown();
            long deadline = System.currentTimeMillis() + 5000;
            while (!cancel.get() && System.currentTimeMillis() < deadline) {
                try {
                    Thread.sleep(20);
                } catch (InterruptedException e) {
                    Thread.currentThread().interrupt();
                    break;
                }
            }
            if (cancel.get()) {
                cancelObserved.countDown();
            }
            // 취소 이후 늦은 완료 이벤트가 오더라도 CANCELLED가 덮어씌워지면 안 된다.
            listener.onEvent(new AgentEvent.TurnCompleted(sessionId, "늦은 완료", 1, Instant.now()));
            return new AgentLoopResult(AgentLoopResult.Status.CANCELLED, "취소됨", List.of(), 1);
        });

        SessionManager manager = new SessionManager(List.of(blockingAdapter), stateMachine, null, null);
        SessionSnapshot started = manager.startSession(
                "blocking", null, "취소 테스트", "오래 걸리는 작업", AutonomyLevel.ASSISTED, NotificationLevel.ERRORS_AND_APPROVALS);

        assertThat(entered.await(5, TimeUnit.SECONDS)).isTrue();
        SessionSnapshot cancelled = manager.cancelSession(started.id());
        assertThat(cancelled.status()).isEqualTo(SessionStatus.CANCELLED);
        assertThat(cancelObserved.await(5, TimeUnit.SECONDS)).isTrue();

        SessionSnapshot afterLateEvent = manager.getSession(started.id());
        assertThat(afterLateEvent.status()).isEqualTo(SessionStatus.CANCELLED);
    }

    @Test
    @DisplayName("취소 이후 어댑터가 FAILED 결과를 돌려주거나 예외를 던져도 CANCELLED 상태가 유지된다")
    void keepsCancelledWhenAdapterFailsAfterCancel() throws Exception {
        SessionSnapshot afterFailedResult = cancelThenFinish(() -> new AgentLoopResult(
                AgentLoopResult.Status.FAILED, "CLI 실행이 제한 시간을 초과했습니다.", List.of(), 1
        ));
        assertThat(afterFailedResult.status()).isEqualTo(SessionStatus.CANCELLED);

        SessionSnapshot afterException = cancelThenFinish(() -> {
            throw new IllegalStateException("CLI 프로세스 강제 종료");
        });
        assertThat(afterException.status()).isEqualTo(SessionStatus.CANCELLED);
        assertThat(afterException.logs()).anyMatch(log -> log.eventType().equals("AdapterError"));
    }

    @Test
    @DisplayName("어댑터가 예기치 않은 런타임 예외를 던지면 세션이 안전하게 FAILED로 전이된다")
    void transitionsToFailedWhenAdapterThrowsUnexpectedException() throws Exception {
        AgentAdapter crashingAdapter = new StubAdapter("crash", (sessionId, prompt, autonomy, listener, cancel) -> {
            throw new IllegalStateException("CLI 프로세스 강제 종료");
        });

        SessionManager manager = new SessionManager(List.of(crashingAdapter), stateMachine, null, null);
        SessionSnapshot started = manager.startSession(
                "crash", null, "예외 테스트", "테스트", AutonomyLevel.AUTO, NotificationLevel.ERRORS_AND_APPROVALS);

        SessionSnapshot failed = awaitSession(manager, started.id(), s -> s.status() == SessionStatus.FAILED);
        assertThat(failed.attentionReason()).isEqualTo("CLI 프로세스 강제 종료");
        assertThat(failed.shouldNotify()).isTrue();
        assertThat(failed.logs()).anyMatch(log -> log.eventType().equals("AdapterError") && log.isError());
    }

    @Test
    @DisplayName("영구 로거와 브로드캐스터에서 예외가 발생해도 세션 실행은 중단되지 않고 정상 완료된다")
    void isolatesPersistenceAndBroadcasterExceptions() throws Exception {
        AgentAdapter okAdapter = new StubAdapter("ok", (sessionId, prompt, autonomy, listener, cancel) -> {
            listener.onEvent(new AgentEvent.TurnStarted(sessionId, 1, Instant.now()));
            listener.onEvent(new AgentEvent.TurnCompleted(sessionId, "무사 완료", 1, Instant.now()));
            return new AgentLoopResult(AgentLoopResult.Status.COMPLETED, "무사 완료", List.of(), 1);
        });

        AgentEventListener failingLogger = event -> {
            throw new RuntimeException("디스크 쓰기 실패");
        };
        SessionEventBroadcaster failingBroadcaster = snapshot -> {
            throw new RuntimeException("WebSocket 브로드캐스트 실패");
        };

        SessionManager manager = new SessionManager(
                List.of(okAdapter), stateMachine, failingLogger, failingBroadcaster);
        SessionSnapshot started = manager.startSession(
                "ok", null, "격리 테스트", "테스트", AutonomyLevel.AUTO, NotificationLevel.ALL);

        SessionSnapshot done = awaitSession(manager, started.id(), s -> s.status() == SessionStatus.UNREAD);
        assertThat(done.finalMessage()).isEqualTo("무사 완료");
    }

    @Test
    @DisplayName("자율성·알림 수준 변경 시 설정이 즉시 반영되고 알림 여부(shouldNotify)가 재계산된다")
    void updatesPreferencesAndRecalculatesShouldNotify() throws Exception {
        AgentAdapter okAdapter = new StubAdapter("ok", (sessionId, prompt, autonomy, listener, cancel) -> {
            listener.onEvent(new AgentEvent.TurnCompleted(sessionId, "완료", 1, Instant.now()));
            return new AgentLoopResult(AgentLoopResult.Status.COMPLETED, "완료", List.of(), 1);
        });

        SessionManager manager = new SessionManager(List.of(okAdapter), stateMachine, null, null);
        SessionSnapshot started = manager.startSession(
                "ok", null, "알림 설정", "테스트", AutonomyLevel.ASSISTED, NotificationLevel.ERRORS_AND_APPROVALS);
        SessionSnapshot unread = awaitSession(manager, started.id(), s -> s.status() == SessionStatus.UNREAD);
        assertThat(unread.shouldNotify()).isFalse();

        SessionSnapshot updated = manager.updatePreferences(unread.id(), AutonomyLevel.AUTO, NotificationLevel.ALL);
        assertThat(updated.autonomyLevel()).isEqualTo(AutonomyLevel.AUTO);
        assertThat(updated.notificationLevel()).isEqualTo(NotificationLevel.ALL);
        assertThat(updated.shouldNotify()).isTrue();
    }

    @Test
    @DisplayName("빈 프롬프트·미등록 어댑터·존재하지 않는 세션 조회 시 명확한 예외를 던진다")
    void rejectsInvalidInputsWithClearExceptions() {
        SessionManager manager = new SessionManager(List.of(), stateMachine, null, null);

        assertThatThrownBy(() -> manager.startSession("fit-demo", null, null, "   ", null, null))
                .isInstanceOf(IllegalArgumentException.class)
                .hasMessageContaining("프롬프트");

        assertThatThrownBy(() -> manager.startSession("unknown-adapter", null, null, "안녕", null, null))
                .isInstanceOf(IllegalArgumentException.class)
                .hasMessageContaining("알 수 없는 어댑터");

        assertThatThrownBy(() -> manager.getSession("sess-missing"))
                .isInstanceOf(NoSuchElementException.class)
                .hasMessageContaining("세션을 찾을 수 없습니다");
    }

    private SessionSnapshot cancelThenFinish(Supplier<AgentLoopResult> finish) throws Exception {
        CountDownLatch entered = new CountDownLatch(1);
        AtomicBoolean finishing = new AtomicBoolean(false);
        CountDownLatch finalBroadcast = new CountDownLatch(1);

        AgentAdapter adapter = new StubAdapter("late-fail", (sessionId, prompt, autonomy, listener, cancel) -> {
            entered.countDown();
            awaitCancel(cancel);
            finishing.set(true);
            return finish.get();
        });
        // 어댑터가 끝난 뒤의 브로드캐스트는 결과 반영(reconcile/markUnexpectedFailure) 직후에만 발생한다.
        SessionEventBroadcaster broadcaster = snapshot -> {
            if (finishing.get()) {
                finalBroadcast.countDown();
            }
        };

        SessionManager manager = new SessionManager(List.of(adapter), stateMachine, null, broadcaster);
        SessionSnapshot started = manager.startSession(
                "late-fail", null, "취소 후 실패", "작업", AutonomyLevel.ASSISTED, NotificationLevel.ERRORS_AND_APPROVALS);

        assertThat(entered.await(5, TimeUnit.SECONDS)).isTrue();
        manager.cancelSession(started.id());
        assertThat(finalBroadcast.await(5, TimeUnit.SECONDS)).isTrue();
        return manager.getSession(started.id());
    }

    @Test
    @DisplayName("모델을 비워 두면 어댑터 기본 모델로 실행하고, 기본 모델이 없으면 null(CLI 기본값)로 넘긴다")
    void usesAdapterDefaultModelWhenModelIsBlank() throws Exception {
        ModelAwareAdapter withDefault = new ModelAwareAdapter("agy", List.of("low", "high"), "low");
        ModelAwareAdapter cliDefault = new ModelAwareAdapter("claude", List.of("sonnet"), null);
        SessionManager manager = new SessionManager(List.of(withDefault, cliDefault), stateMachine, null, null);

        SessionSnapshot first = manager.startSession("agy", "  ", null, "작업", null, null);
        SessionSnapshot second = manager.startSession("claude", null, null, "작업", null, null);

        assertThat(first.model()).isEqualTo("low");
        assertThat(withDefault.received().get(5, TimeUnit.SECONDS)).isEqualTo("low");
        assertThat(second.model()).isNull();
        assertThat(cliDefault.received().get(5, TimeUnit.SECONDS)).isNull();
    }

    @Test
    @DisplayName("목록 안의 모델을 고르면 앞뒤 공백을 정리해 어댑터에 그대로 넘기고 스냅샷에 남긴다")
    void passesSelectedModelToAdapter() throws Exception {
        ModelAwareAdapter adapter = new ModelAwareAdapter("codex", List.of("luna", "terra"), null);
        SessionManager manager = new SessionManager(List.of(adapter), stateMachine, null, null);

        SessionSnapshot started = manager.startSession("codex", " terra ", null, "작업", null, null);

        assertThat(started.model()).isEqualTo("terra");
        assertThat(adapter.received().get(5, TimeUnit.SECONDS)).isEqualTo("terra");
        assertThat(manager.listAdapters().getFirst().models()).containsExactly("luna", "terra");
    }

    @Test
    @DisplayName("목록에 없는 모델이나 모델 선택을 지원하지 않는 어댑터에 모델을 지정하면 세션을 만들지 않고 거절한다")
    void rejectsUnsupportedModel(@TempDir Path workspace) {
        ModelAwareAdapter adapter = new ModelAwareAdapter("codex", List.of("luna"), null);
        SessionManager manager = new SessionManager(
                List.of(adapter, new DemoHarnessAdapter(workspace)), stateMachine, null, null
        );

        assertThatThrownBy(() -> manager.startSession("codex", "gpt-unknown", null, "작업", null, null))
                .isInstanceOf(IllegalArgumentException.class)
                .hasMessageContaining("지원하지 않는 모델");
        assertThatThrownBy(() -> manager.startSession("fit-demo", "sonnet", null, "작업", null, null))
                .isInstanceOf(IllegalArgumentException.class)
                .hasMessageContaining("지원하지 않는 모델");
        assertThat(manager.listSessions(false)).isEmpty();
        assertThat(adapter.received()).isNotDone();
    }

    private void awaitCancel(AtomicBoolean cancel) {
        Instant deadline = Instant.now().plusSeconds(5);
        while (!cancel.get() && Instant.now().isBefore(deadline)) {
            try {
                Thread.sleep(20);
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
                return;
            }
        }
    }

    private SessionSnapshot awaitSession(
            SessionManager manager,
            String sessionId,
            Predicate<SessionSnapshot> condition
    ) throws InterruptedException {
        Instant deadline = Instant.now().plus(Duration.ofSeconds(5));
        SessionSnapshot latest = manager.getSession(sessionId);
        while (!condition.test(latest) && Instant.now().isBefore(deadline)) {
            Thread.sleep(25);
            latest = manager.getSession(sessionId);
        }
        assertThat(condition.test(latest))
                .as("세션 %s가 기대 상태에 도달해야 함 (현재 상태: %s)", sessionId, latest.status())
                .isTrue();
        return latest;
    }

    @FunctionalInterface
    private interface StubExecutor {
        AgentLoopResult execute(
                String sessionId,
                String prompt,
                AutonomyLevel autonomyLevel,
                AgentEventListener listener,
                AtomicBoolean cancelSignal
        );
    }

    private record StubAdapter(String id, StubExecutor executor) implements AgentAdapter {
        @Override
        public String displayName() {
            return id;
        }

        @Override
        public String description() {
            return id;
        }

        @Override
        public AgentLoopResult execute(
                String sessionId,
                String prompt,
                String model,
                AutonomyLevel autonomyLevel,
                AgentEventListener listener,
                AtomicBoolean cancelSignal
        ) {
            return executor.execute(sessionId, prompt, autonomyLevel, listener, cancelSignal);
        }
    }

    /** 실행 시 넘겨받은 모델을 기록하고 바로 정상 완료하는 테스트용 어댑터. */
    private record ModelAwareAdapter(
            String id,
            List<String> models,
            String defaultModel,
            CompletableFuture<String> received
    ) implements AgentAdapter {
        ModelAwareAdapter(String id, List<String> models, String defaultModel) {
            this(id, models, defaultModel, new CompletableFuture<>());
        }

        @Override
        public String displayName() {
            return id;
        }

        @Override
        public String description() {
            return id;
        }

        @Override
        public AgentLoopResult execute(
                String sessionId,
                String prompt,
                String model,
                AutonomyLevel autonomyLevel,
                AgentEventListener listener,
                AtomicBoolean cancelSignal
        ) {
            received.complete(model);
            return new AgentLoopResult(AgentLoopResult.Status.COMPLETED, "완료", List.of(), 1);
        }
    }
}
