package com.fit;

import org.junit.jupiter.api.DisplayName;
import org.junit.jupiter.api.Test;
import org.springframework.boot.test.context.SpringBootTest;

/**
 * FIT Spring Boot 애플리케이션의 기본 컨텍스트 기동을 검증한다.
 */
@SpringBootTest
@DisplayName("FIT 애플리케이션 기본 기동 테스트")
class FitApplicationTests {

	@Test
	@DisplayName("Spring Boot 애플리케이션 컨텍스트가 정상적으로 기동된다")
	void contextLoads() {
	}

}
