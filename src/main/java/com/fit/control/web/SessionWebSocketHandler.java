package com.fit.control.web;

import com.fit.control.core.SessionEventBroadcaster;
import com.fit.control.model.SessionSnapshot;
import java.io.IOException;
import java.util.Set;
import java.util.concurrent.ConcurrentHashMap;
import lombok.RequiredArgsConstructor;
import lombok.extern.slf4j.Slf4j;
import org.springframework.stereotype.Component;
import org.springframework.web.socket.CloseStatus;
import org.springframework.web.socket.TextMessage;
import org.springframework.web.socket.WebSocketSession;
import org.springframework.web.socket.handler.TextWebSocketHandler;
import tools.jackson.databind.ObjectMapper;

/**
 * 관제실 웹 UI에 세션 상태 스냅샷을 실시간 브로드캐스트하는 WebSocket 핸들러.
 * 개별 클라이언트 전송 실패는 격리해 다른 클라이언트나 에이전트 실행에 영향을 주지 않는다.
 */
@Slf4j
@Component
@RequiredArgsConstructor
public class SessionWebSocketHandler extends TextWebSocketHandler implements SessionEventBroadcaster {

    private final ObjectMapper objectMapper;
    private final Set<WebSocketSession> clients = ConcurrentHashMap.newKeySet();

    @Override
    public void afterConnectionEstablished(WebSocketSession session) {
        clients.add(session);
    }

    @Override
    public void afterConnectionClosed(WebSocketSession session, CloseStatus status) {
        clients.remove(session);
    }

    @Override
    public void handleTransportError(WebSocketSession session, Throwable exception) {
        clients.remove(session);
    }

    @Override
    public void broadcast(SessionSnapshot snapshot) {
        if (clients.isEmpty() || snapshot == null) {
            return;
        }
        String json = objectMapper.writeValueAsString(snapshot);
        TextMessage message = new TextMessage(json);
        for (WebSocketSession client : clients) {
            sendSafely(client, message);
        }
    }

    private void sendSafely(WebSocketSession client, TextMessage message) {
        if (!client.isOpen()) {
            clients.remove(client);
            return;
        }
        synchronized (client) {
            try {
                client.sendMessage(message);
            } catch (IOException | IllegalStateException e) {
                log.debug("WebSocket 전송 실패로 클라이언트 연결을 정리합니다: {}", e.getMessage());
                clients.remove(client);
            }
        }
    }
}
