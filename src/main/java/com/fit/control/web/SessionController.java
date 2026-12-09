package com.fit.control.web;

import com.fit.control.core.SessionManager;
import com.fit.control.model.AutonomyLevel;
import com.fit.control.model.NotificationLevel;
import com.fit.control.model.SessionSnapshot;
import java.util.List;
import java.util.Map;
import java.util.NoSuchElementException;
import lombok.RequiredArgsConstructor;
import org.springframework.http.HttpStatus;
import org.springframework.http.ResponseEntity;
import org.springframework.web.bind.annotation.ExceptionHandler;
import org.springframework.web.bind.annotation.GetMapping;
import org.springframework.web.bind.annotation.PatchMapping;
import org.springframework.web.bind.annotation.PathVariable;
import org.springframework.web.bind.annotation.PostMapping;
import org.springframework.web.bind.annotation.RequestBody;
import org.springframework.web.bind.annotation.RequestMapping;
import org.springframework.web.bind.annotation.RequestParam;
import org.springframework.web.bind.annotation.RestController;

/**
 * FIT 로컬 웹 관제실용 REST API.
 * UI는 이 API와 /ws/sessions WebSocket만 통해 코어(SessionManager)와 통신한다.
 */
@RestController
@RequestMapping("/api")
@RequiredArgsConstructor
public class SessionController {

    private final SessionManager sessionManager;

    @GetMapping("/adapters")
    public List<SessionManager.AdapterSummary> listAdapters() {
        return sessionManager.listAdapters();
    }

    @GetMapping("/sessions")
    public List<SessionSnapshot> listSessions(
            @RequestParam(name = "needsReviewOnly", defaultValue = "false") boolean needsReviewOnly
    ) {
        return sessionManager.listSessions(needsReviewOnly);
    }

    @GetMapping("/sessions/{id}")
    public SessionSnapshot getSession(@PathVariable String id) {
        return sessionManager.getSession(id);
    }

    @PostMapping("/sessions")
    public ResponseEntity<SessionSnapshot> createSession(@RequestBody CreateSessionRequest request) {
        SessionSnapshot created = sessionManager.startSession(
                request.adapterId(),
                request.model(),
                request.title(),
                request.prompt(),
                request.autonomyLevel(),
                request.notificationLevel()
        );
        return ResponseEntity.status(HttpStatus.CREATED).body(created);
    }

    @PostMapping("/sessions/{id}/read")
    public SessionSnapshot markRead(@PathVariable String id) {
        return sessionManager.markRead(id);
    }

    @PostMapping("/sessions/{id}/cancel")
    public SessionSnapshot cancelSession(@PathVariable String id) {
        return sessionManager.cancelSession(id);
    }

    @PatchMapping("/sessions/{id}/preferences")
    public SessionSnapshot updatePreferences(
            @PathVariable String id,
            @RequestBody UpdatePreferencesRequest request
    ) {
        return sessionManager.updatePreferences(id, request.autonomyLevel(), request.notificationLevel());
    }

    @ExceptionHandler(IllegalArgumentException.class)
    public ResponseEntity<Map<String, String>> handleBadRequest(IllegalArgumentException e) {
        return ResponseEntity.badRequest().body(Map.of("error", e.getMessage()));
    }

    @ExceptionHandler(NoSuchElementException.class)
    public ResponseEntity<Map<String, String>> handleNotFound(NoSuchElementException e) {
        return ResponseEntity.status(HttpStatus.NOT_FOUND).body(Map.of("error", e.getMessage()));
    }

    public record CreateSessionRequest(
            String adapterId,
            String model,
            String title,
            String prompt,
            AutonomyLevel autonomyLevel,
            NotificationLevel notificationLevel
    ) {}

    public record UpdatePreferencesRequest(
            AutonomyLevel autonomyLevel,
            NotificationLevel notificationLevel
    ) {}
}
