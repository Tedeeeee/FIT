package com.fit.control.core;

import com.fit.control.adapter.AgentAdapter;
import com.fit.control.model.AutonomyLevel;
import com.fit.control.model.NotificationLevel;
import com.fit.control.model.SessionLogEntry;
import com.fit.control.model.SessionSnapshot;
import com.fit.control.model.SessionStatus;
import com.fit.harness.event.AgentEvent;
import com.fit.harness.event.AgentEventListener;
import com.fit.harness.loop.AgentLoopResult;
import java.time.Instant;
import java.util.ArrayList;
import java.util.Collections;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.NoSuchElementException;
import java.util.Objects;
import java.util.UUID;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.Executor;
import java.util.concurrent.Executors;
import java.util.concurrent.atomic.AtomicBoolean;
import lombok.extern.slf4j.Slf4j;

/**
 * FIT 위층 관제실의 단일 진실 공급원(SSOT) 세션 코어.
 * - 모든 세션 상태를 소유하고 스레드 안전하게 전이하며, 외부에는 불변 SessionSnapshot만 제공한다.
 * - Virtual Thread에서 각 세션을 비동기로 실행하고, 이벤트 발생마다 상태 갱신 및 브로드캐스트한다.
 */
@Slf4j
public class SessionManager {

    private static final Executor VIRTUAL_EXECUTOR = Executors.newVirtualThreadPerTaskExecutor();
    private static final int MAX_TITLE_LENGTH = 36;

    private final Map<String, AgentAdapter> adapters;
    private final SessionStateMachine stateMachine;
    private final AgentEventListener persistenceListener;
    private final SessionEventBroadcaster broadcaster;
    private final Map<String, ManagedSession> sessions = new ConcurrentHashMap<>();

    public SessionManager(
            List<AgentAdapter> adapterList,
            SessionStateMachine stateMachine,
            AgentEventListener persistenceListener,
            SessionEventBroadcaster broadcaster
    ) {
        Map<String, AgentAdapter> map = new LinkedHashMap<>();
        for (AgentAdapter adapter : Objects.requireNonNull(adapterList)) {
            map.put(adapter.id(), adapter);
        }
        this.adapters = Collections.unmodifiableMap(map); // 등록 순서 = UI 어댑터 목록 순서
        this.stateMachine = Objects.requireNonNull(stateMachine);
        this.persistenceListener = persistenceListener == null ? AgentEventListener.noop() : persistenceListener;
        this.broadcaster = broadcaster == null ? SessionEventBroadcaster.noop() : broadcaster;
    }

    public List<AdapterSummary> listAdapters() {
        return adapters.values().stream()
                .map(a -> new AdapterSummary(a.id(), a.displayName(), a.description(), a.models(), a.defaultModel()))
                .toList();
    }

    public SessionSnapshot startSession(
            String adapterId,
            String model,
            String title,
            String prompt,
            AutonomyLevel autonomyLevel,
            NotificationLevel notificationLevel
    ) {
        if (prompt == null || prompt.isBlank()) {
            throw new IllegalArgumentException("프롬프트는 비어 있을 수 없습니다.");
        }
        AgentAdapter adapter = adapters.get(adapterId);
        if (adapter == null) {
            throw new IllegalArgumentException("알 수 없는 어댑터입니다: " + adapterId);
        }
        String resolvedModel = resolveModel(adapter, model);

        String sessionId = "sess-" + UUID.randomUUID().toString().substring(0, 8);
        String resolvedTitle = resolveTitle(title, prompt);
        AutonomyLevel safeAutonomy = autonomyLevel == null ? AutonomyLevel.ASSISTED : autonomyLevel;
        NotificationLevel safeNotif = notificationLevel == null
                ? NotificationLevel.ERRORS_AND_APPROVALS
                : notificationLevel;

        ManagedSession managed = new ManagedSession(
                sessionId, resolvedTitle, adapter.id(), resolvedModel, prompt, safeAutonomy, safeNotif
        );
        sessions.put(sessionId, managed);

        SessionSnapshot initial = managed.toSnapshot(stateMachine);
        safeBroadcast(initial);

        CompletableFuture.runAsync(() -> runAdapter(managed, adapter), VIRTUAL_EXECUTOR);
        return initial;
    }

    public List<SessionSnapshot> listSessions(boolean needsReviewOnly) {
        return sessions.values().stream()
                .map(s -> s.toSnapshot(stateMachine))
                .filter(s -> !needsReviewOnly || s.status() == SessionStatus.NEEDS_REVIEW)
                .sorted(SessionStateMachine.SIDEBAR_ORDER)
                .toList();
    }

    public SessionSnapshot getSession(String sessionId) {
        return requireSession(sessionId).toSnapshot(stateMachine);
    }

    public SessionSnapshot markRead(String sessionId) {
        ManagedSession session = requireSession(sessionId);
        SessionSnapshot updated = session.applyMarkRead(stateMachine);
        safeBroadcast(updated);
        return updated;
    }

    public SessionSnapshot cancelSession(String sessionId) {
        ManagedSession session = requireSession(sessionId);
        SessionSnapshot updated = session.applyCancel(stateMachine);
        safeBroadcast(updated);
        return updated;
    }

    public SessionSnapshot updatePreferences(
            String sessionId,
            AutonomyLevel autonomyLevel,
            NotificationLevel notificationLevel
    ) {
        ManagedSession session = requireSession(sessionId);
        SessionSnapshot updated = session.updatePreferences(autonomyLevel, notificationLevel, stateMachine);
        safeBroadcast(updated);
        return updated;
    }

    private void runAdapter(ManagedSession managed, AgentAdapter adapter) {
        AgentEventListener combinedListener = event -> {
            safePersist(event);
            SessionSnapshot snapshot = managed.onEvent(event, stateMachine);
            safeBroadcast(snapshot);
        };

        try {
            AgentLoopResult result = adapter.execute(
                    managed.id, managed.prompt, managed.model, managed.autonomyLevel, combinedListener, managed.cancelSignal
            );
            SessionSnapshot finalSnapshot = managed.reconcileResult(result, stateMachine);
            safeBroadcast(finalSnapshot);
        } catch (RuntimeException e) {
            String msg = e.getMessage() == null || e.getMessage().isBlank()
                    ? e.getClass().getSimpleName()
                    : e.getMessage();
            SessionSnapshot failed = managed.markUnexpectedFailure(msg, stateMachine);
            safeBroadcast(failed);
        }
    }

    private ManagedSession requireSession(String sessionId) {
        ManagedSession session = sessions.get(sessionId);
        if (session == null) {
            throw new NoSuchElementException("세션을 찾을 수 없습니다: " + sessionId);
        }
        return session;
    }

    private void safePersist(AgentEvent event) {
        try {
            persistenceListener.onEvent(event);
        } catch (RuntimeException e) {
            log.warn("세션 이벤트 영구 기록 중 예외를 격리했습니다: {}", e.getMessage());
        }
    }

    private void safeBroadcast(SessionSnapshot snapshot) {
        try {
            broadcaster.broadcast(snapshot);
        } catch (RuntimeException e) {
            log.warn("세션 스냅샷 브로드캐스트 중 예외를 격리했습니다: {}", e.getMessage());
        }
    }

    /**
     * 모델을 비워 두면 어댑터 기본 모델을 쓰고, 지정하면 어댑터가 공개한 목록 안의 값만 허용한다.
     */
    private static String resolveModel(AgentAdapter adapter, String requested) {
        if (requested == null || requested.isBlank()) {
            return adapter.defaultModel();
        }
        String model = requested.trim();
        if (!adapter.models().contains(model)) {
            throw new IllegalArgumentException(adapter.displayName() + "에서 지원하지 않는 모델입니다: " + model);
        }
        return model;
    }

    private String resolveTitle(String title, String prompt) {
        if (title != null && !title.isBlank()) {
            return title.trim();
        }
        String singleLine = prompt.trim().replaceAll("\\s+", " ");
        return singleLine.length() <= MAX_TITLE_LENGTH
                ? singleLine
                : singleLine.substring(0, MAX_TITLE_LENGTH) + "...";
    }

    public record AdapterSummary(
            String id,
            String displayName,
            String description,
            List<String> models,
            String defaultModel
    ) {}

    private static final class ManagedSession {
        final String id;
        final String title;
        final String adapterId;
        final String model;
        final String prompt;
        final Instant createdAt;
        final AtomicBoolean cancelSignal = new AtomicBoolean(false);
        final List<SessionLogEntry> logs = new ArrayList<>();

        volatile AutonomyLevel autonomyLevel;
        volatile NotificationLevel notificationLevel;
        SessionStatus status = SessionStatus.WORKING;
        String attentionReason;
        String finalMessage;
        Instant updatedAt;

        ManagedSession(
                String id,
                String title,
                String adapterId,
                String model,
                String prompt,
                AutonomyLevel autonomyLevel,
                NotificationLevel notificationLevel
        ) {
            this.id = id;
            this.title = title;
            this.adapterId = adapterId;
            this.model = model;
            this.prompt = prompt;
            this.autonomyLevel = autonomyLevel;
            this.notificationLevel = notificationLevel;
            this.createdAt = Instant.now();
            this.updatedAt = this.createdAt;
        }

        synchronized SessionSnapshot onEvent(AgentEvent event, SessionStateMachine stateMachine) {
            this.status = stateMachine.transitionOnEvent(this.status, event);
            this.updatedAt = event.timestamp();
            this.logs.add(toLogEntry(event));
            switch (event) {
                case AgentEvent.NeedsUserInput e -> this.attentionReason = e.reason();
                case AgentEvent.TurnCompleted e -> this.finalMessage = e.finalMessage();
                case AgentEvent.TurnFailed e -> this.attentionReason = e.reason();
                default -> {}
            }
            return toSnapshot(stateMachine);
        }

        synchronized SessionSnapshot reconcileResult(AgentLoopResult result, SessionStateMachine stateMachine) {
            // 사용자가 이미 취소한 세션은 뒤늦게 도착한 실행 결과(FAILED·NEEDS_USER_INPUT 등)로 덮어쓰지 않는다.
            if (result == null || this.status == SessionStatus.CANCELLED) {
                return toSnapshot(stateMachine);
            }
            this.updatedAt = Instant.now();
            switch (result.status()) {
                case CANCELLED -> {
                    this.status = SessionStatus.CANCELLED;
                    this.attentionReason = result.message();
                }
                case NEEDS_USER_INPUT -> {
                    this.status = SessionStatus.NEEDS_REVIEW;
                    this.attentionReason = result.message();
                }
                case FAILED -> {
                    this.status = SessionStatus.FAILED;
                    this.attentionReason = result.message();
                }
                case COMPLETED -> {
                    if (this.status != SessionStatus.DONE) {
                        this.status = SessionStatus.UNREAD;
                    }
                    this.finalMessage = result.message();
                }
            }
            return toSnapshot(stateMachine);
        }

        synchronized SessionSnapshot markUnexpectedFailure(String reason, SessionStateMachine stateMachine) {
            this.updatedAt = Instant.now();
            this.logs.add(new SessionLogEntry("AdapterError", reason, true, this.updatedAt));
            if (this.status != SessionStatus.CANCELLED) {
                this.status = SessionStatus.FAILED;
                this.attentionReason = reason;
            }
            return toSnapshot(stateMachine);
        }

        synchronized SessionSnapshot applyMarkRead(SessionStateMachine stateMachine) {
            this.status = stateMachine.markRead(this.status);
            this.updatedAt = Instant.now();
            return toSnapshot(stateMachine);
        }

        synchronized SessionSnapshot applyCancel(SessionStateMachine stateMachine) {
            this.cancelSignal.set(true);
            this.status = stateMachine.markCancelled(this.status);
            this.attentionReason = "사용자에 의해 취소 요청됨";
            this.updatedAt = Instant.now();
            this.logs.add(new SessionLogEntry("CancelRequested", this.attentionReason, false, this.updatedAt));
            return toSnapshot(stateMachine);
        }

        synchronized SessionSnapshot updatePreferences(
                AutonomyLevel autonomy,
                NotificationLevel notification,
                SessionStateMachine stateMachine
        ) {
            if (autonomy != null) {
                this.autonomyLevel = autonomy;
            }
            if (notification != null) {
                this.notificationLevel = notification;
            }
            this.updatedAt = Instant.now();
            return toSnapshot(stateMachine);
        }

        synchronized SessionSnapshot toSnapshot(SessionStateMachine stateMachine) {
            return new SessionSnapshot(
                    id, title, adapterId, model, prompt, status, autonomyLevel, notificationLevel,
                    attentionReason, finalMessage, stateMachine.shouldNotify(status, notificationLevel),
                    createdAt, updatedAt, logs
            );
        }

        private SessionLogEntry toLogEntry(AgentEvent event) {
            return switch (event) {
                case AgentEvent.TurnStarted e -> new SessionLogEntry(
                        "TurnStarted", "턴 #" + e.turnIndex() + " 시작", false, e.timestamp()
                );
                case AgentEvent.TurnRetried e -> new SessionLogEntry(
                        "TurnRetried", "토큰 한도 상향 재시도 (maxTokens=" + e.nextMaxTokens() + "): " + e.reason(), false, e.timestamp()
                );
                case AgentEvent.ToolRequested e -> new SessionLogEntry(
                        "ToolRequested", "도구 요청: " + e.toolName() + " " + e.arguments(), false, e.timestamp()
                );
                case AgentEvent.ToolBlocked e -> new SessionLogEntry(
                        "ToolBlocked", "보안 훅 차단 (" + e.toolName() + "): " + e.reason(), true, e.timestamp()
                );
                case AgentEvent.ToolExecuted e -> new SessionLogEntry(
                        "ToolExecuted", "도구 실행 (" + e.toolName() + ", " + e.durationMs() + "ms): " + abbreviate(e.output()),
                        e.isError(), e.timestamp()
                );
                case AgentEvent.NeedsUserInput e -> new SessionLogEntry(
                        "NeedsUserInput", "확인 필요 (" + e.attemptCount() + "회): " + e.reason(), true, e.timestamp()
                );
                case AgentEvent.TurnCompleted e -> new SessionLogEntry(
                        "TurnCompleted", "완료 (총 " + e.turnCount() + "턴): " + abbreviate(e.finalMessage()), false, e.timestamp()
                );
                case AgentEvent.TurnFailed e -> new SessionLogEntry(
                        "TurnFailed", "실패: " + e.reason(), true, e.timestamp()
                );
            };
        }

        private String abbreviate(String text) {
            if (text == null) {
                return "";
            }
            String single = text.replaceAll("\\s+", " ").trim();
            return single.length() <= 140 ? single : single.substring(0, 140) + "...";
        }
    }
}
