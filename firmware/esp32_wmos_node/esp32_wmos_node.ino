/*
 * esp32_wmos_node.ino - Companion ESP32/ESP32-S3 Firmware for WMOS v6.0.0
 *
 * Dual-transport IoT node compatible with WMOS:
 *   1. Serial UART (115200 8N1) on both USB Serial and Serial1 (COM2 bridge)
 *      Commands: temp, LED=ON, LED=OFF, STATUS
 *      Reply format: TEMP=24C LED=ON\n
 *   2. Wi-Fi STA:
 *      - HTTP WebServer on port 18080: /iot/lamp/on, /iot/lamp/off, /iot/status
 *      - UDP listener on port 18888: "ON", "OFF", "STATUS"
 *      - Lightweight raw WiFiClient MQTT 3.1.1 subscriber on port 11883
 *        Subscribes to "home/ac/power" and "home/lamp"
 */

#include <WiFi.h>
#include <WebServer.h>
#include <WiFiUdp.h>

// Set to 1 if DHT sensor library and 0.96" SSD1306 library are installed.
// Keep at 0 for zero-dependency compilation with standard arduino-esp32 core.
#define USE_DHT22 0

#if USE_DHT22
#include <DHT.h>
#define DHT_TYPE DHT22
#endif

// ============================================================================
// User Configuration
// ============================================================================
static const char *WIFI_SSID = "WMOS-LAB";
static const char *WIFI_PASS = "wmos1234";

static const IPAddress MQTT_BROKER_IP(10, 0, 2, 2);
static const uint16_t MQTT_BROKER_PORT = 11883;
static const char *MQTT_CLIENT_ID = "esp32-wmos-node";
static const char *MQTT_TOPIC_AC = "home/ac/power";
static const char *MQTT_TOPIC_LAMP = "home/lamp";

static const uint16_t HTTP_PORT = 18080;
static const uint16_t UDP_PORT = 18888;
static const uint32_t UART_BAUD = 115200;

// ESP32-S3 DevKit default GPIO mapping (adjust for classic ESP32 if needed)
static const int LED_PIN = 2;
static const int RELAY_PIN = 4;
static const int DHT_PIN = 5;
static const int UART1_RX_PIN = 18;
static const int UART1_TX_PIN = 17;

// ============================================================================
// Global State & Networking Objects
// ============================================================================
WebServer httpServer(HTTP_PORT);
WiFiUDP udpServer;
WiFiClient mqttClient;

#if USE_DHT22
DHT dht(DHT_PIN, DHT_TYPE);
#endif

static bool g_ledOn = false;
static bool g_lampOn = false;
static bool g_acOn = false;
static bool g_plugOn = false;
static int g_tempC = 24;

static String g_usbLine;
static String g_com2Line;

static uint32_t g_lastSensorMs = 0;
static uint32_t g_lastWifiCheckMs = 0;
static uint32_t g_lastMqttRetryMs = 0;
static uint32_t g_lastMqttPingMs = 0;
static bool g_mqttConnected = false;
static uint16_t g_mqttPacketId = 1;

// ============================================================================
// Hardware & Sensor Helpers
// ============================================================================
static void applyOutputs() {
  digitalWrite(LED_PIN, g_ledOn ? HIGH : LOW);
  digitalWrite(RELAY_PIN, (g_plugOn || g_ledOn) ? HIGH : LOW);
}

static void refreshTemperature() {
#if USE_DHT22
  float t = dht.readTemperature();
  if (!isnan(t)) {
    g_tempC = static_cast<int>(t + 0.5f);
  }
#else
  // Deterministic indoor baseline around 24C when DHT22 macro is disabled
  g_tempC = 24;
#endif
}

static String buildUartStatusLine() {
  String out = "TEMP=";
  out += String(g_tempC);
  out += "C LED=";
  out += (g_ledOn ? "ON" : "OFF");
  return out;
}

// ============================================================================
// Serial UART Command Processor (WMOS COM2 0x2F8 Compatible)
// ============================================================================
static void handleUartLine(Stream &port, const String &raw) {
  String cmd = raw;
  cmd.trim();
  if (cmd.length() == 0) {
    return;
  }

  String upper = cmd;
  upper.toUpperCase();

  if (upper == "TEMP" || upper == "STATUS") {
    refreshTemperature();
    port.print(buildUartStatusLine());
    port.print('\n');
    return;
  }

  if (upper == "LED=ON") {
    g_ledOn = true;
    applyOutputs();
    refreshTemperature();
    port.print(buildUartStatusLine());
    port.print('\n');
    return;
  }

  if (upper == "LED=OFF") {
    g_ledOn = false;
    applyOutputs();
    refreshTemperature();
    port.print(buildUartStatusLine());
    port.print('\n');
    return;
  }

  port.print("ERR UNKNOWN CMD\n");
}

static void pollUartStream(Stream &port, String &lineBuf) {
  while (port.available() > 0) {
    char c = static_cast<char>(port.read());
    if (c == '\r') {
      continue;
    }
    if (c == '\n') {
      handleUartLine(port, lineBuf);
      lineBuf = "";
    } else if (lineBuf.length() < 120) {
      lineBuf += c;
    }
  }
}

// ============================================================================
// HTTP Handlers (Port 18080 - WMOS DeviceKind::WifiHttp)
// ============================================================================
static void handleHttpLampOn() {
  g_lampOn = true;
  g_ledOn = true;
  applyOutputs();
  httpServer.send(200, "text/plain", "OK lamp=on\n");
}

static void handleHttpLampOff() {
  g_lampOn = false;
  g_ledOn = false;
  applyOutputs();
  httpServer.send(200, "text/plain", "OK lamp=off\n");
}

static void handleHttpStatus() {
  refreshTemperature();
  String json = "{";
  json += "\"lamp\":\"" + String(g_lampOn ? "on" : "off") + "\",";
  json += "\"ac\":\"" + String(g_acOn ? "on" : "off") + "\",";
  json += "\"plug\":\"" + String(g_plugOn ? "on" : "off") + "\",";
  json += "\"led\":\"" + String(g_ledOn ? "on" : "off") + "\",";
  json += "\"tempC\":" + String(g_tempC) + ",";
  json += "\"ip\":\"" + WiFi.localIP().toString() + "\",";
  json += "\"uptimeSec\":" + String(millis() / 1000UL);
  json += "}\n";
  httpServer.send(200, "application/json", json);
}

// ============================================================================
// UDP Handler (Port 18888 - WMOS DeviceKind::WifiUdp)
// ============================================================================
static void pollUdpServer() {
  int packetSize = udpServer.parsePacket();
  if (packetSize <= 0) {
    return;
  }

  char buf[64];
  int len = udpServer.read(buf, sizeof(buf) - 1);
  if (len <= 0) {
    return;
  }
  buf[len] = '\0';

  String msg(buf);
  msg.trim();
  msg.toUpperCase();

  String reply = "ERR\n";
  if (msg == "ON") {
    g_plugOn = true;
    applyOutputs();
    reply = "OK ON\n";
  } else if (msg == "OFF") {
    g_plugOn = false;
    applyOutputs();
    reply = "OK OFF\n";
  } else if (msg == "STATUS") {
    reply = g_plugOn ? "ON\n" : "OFF\n";
  }

  udpServer.beginPacket(udpServer.remoteIP(), udpServer.remotePort());
  udpServer.write(reinterpret_cast<const uint8_t *>(reply.c_str()), reply.length());
  udpServer.endPacket();
}

// ============================================================================
// Lightweight Raw WiFiClient MQTT 3.1.1 Subscriber (Port 11883)
// ============================================================================
static size_t encodeMqttString(uint8_t *dst, const char *str) {
  size_t len = strlen(str);
  dst[0] = static_cast<uint8_t>((len >> 8) & 0xFF);
  dst[1] = static_cast<uint8_t>(len & 0xFF);
  memcpy(dst + 2, str, len);
  return len + 2;
}

static size_t encodeRemainingLength(uint8_t *dst, size_t remLen) {
  size_t idx = 0;
  do {
    uint8_t encoded = static_cast<uint8_t>(remLen % 128);
    remLen /= 128;
    if (remLen > 0) {
      encoded |= 0x80;
    }
    dst[idx++] = encoded;
  } while (remLen > 0 && idx < 4);
  return idx;
}

static bool mqttSendConnect() {
  uint8_t varAndPayload[128];
  size_t p = 0;

  // Protocol Name: "MQTT", Level: 4 (3.1.1), Flags: 0x02 (Clean Session), KeepAlive: 60s
  p += encodeMqttString(varAndPayload + p, "MQTT");
  varAndPayload[p++] = 0x04;
  varAndPayload[p++] = 0x02;
  varAndPayload[p++] = 0x00;
  varAndPayload[p++] = 60;
  p += encodeMqttString(varAndPayload + p, MQTT_CLIENT_ID);

  uint8_t pkt[136];
  pkt[0] = 0x10; // CONNECT
  size_t rlBytes = encodeRemainingLength(pkt + 1, p);
  memcpy(pkt + 1 + rlBytes, varAndPayload, p);
  size_t total = 1 + rlBytes + p;

  if (mqttClient.write(pkt, total) != total) {
    return false;
  }

  uint32_t start = millis();
  while (mqttClient.available() < 4 && (millis() - start) < 2000) {
    delay(5);
  }
  if (mqttClient.available() < 4) {
    return false;
  }

  uint8_t ack[4];
  mqttClient.read(ack, 4);
  return (ack[0] == 0x20 && ack[1] == 0x02 && ack[3] == 0x00);
}

static bool mqttSendSubscribe(const char *topic) {
  uint8_t body[128];
  size_t p = 0;
  uint16_t pid = g_mqttPacketId++;
  body[p++] = static_cast<uint8_t>((pid >> 8) & 0xFF);
  body[p++] = static_cast<uint8_t>(pid & 0xFF);
  p += encodeMqttString(body + p, topic);
  body[p++] = 0x00; // Requested QoS 0

  uint8_t pkt[136];
  pkt[0] = 0x82; // SUBSCRIBE with reserved flags 0010
  size_t rlBytes = encodeRemainingLength(pkt + 1, p);
  memcpy(pkt + 1 + rlBytes, body, p);
  size_t total = 1 + rlBytes + p;

  return mqttClient.write(pkt, total) == total;
}

static void applyMqttMessage(const String &topic, const String &payload) {
  String p = payload;
  p.trim();
  p.toLowerCase();

  bool turnOn = (p == "on" || p == "1" || p == "true");
  bool turnOff = (p == "off" || p == "0" || p == "false");

  if (topic == MQTT_TOPIC_AC) {
    if (turnOn) g_acOn = true;
    if (turnOff) g_acOn = false;
  } else if (topic == MQTT_TOPIC_LAMP) {
    if (turnOn) {
      g_lampOn = true;
      g_ledOn = true;
    }
    if (turnOff) {
      g_lampOn = false;
      g_ledOn = false;
    }
    applyOutputs();
  }
}

static bool readMqttRemainingLength(uint32_t &outLen) {
  uint32_t multiplier = 1;
  uint32_t value = 0;
  for (int i = 0; i < 4; ++i) {
    uint32_t waitStart = millis();
    while (mqttClient.available() == 0 && (millis() - waitStart) < 200) {
      delay(1);
    }
    if (mqttClient.available() == 0) {
      return false;
    }
    int raw = mqttClient.read();
    if (raw < 0) {
      return false;
    }
    uint8_t encoded = static_cast<uint8_t>(raw);
    value += static_cast<uint32_t>(encoded & 0x7F) * multiplier;
    if ((encoded & 0x80) == 0) {
      outLen = value;
      return true;
    }
    multiplier *= 128;
  }
  return false;
}

static void pollMqtt() {
  if (WiFi.status() != WL_CONNECTED) {
    g_mqttConnected = false;
    return;
  }

  uint32_t now = millis();
  if (!mqttClient.connected()) {
    g_mqttConnected = false;
    if (now - g_lastMqttRetryMs < 5000) {
      return;
    }
    g_lastMqttRetryMs = now;
    if (mqttClient.connect(MQTT_BROKER_IP, MQTT_BROKER_PORT)) {
      if (mqttSendConnect() &&
          mqttSendSubscribe(MQTT_TOPIC_AC) &&
          mqttSendSubscribe(MQTT_TOPIC_LAMP)) {
        g_mqttConnected = true;
        g_lastMqttPingMs = now;
      } else {
        mqttClient.stop();
      }
    }
    return;
  }

  if (now - g_lastMqttPingMs >= 25000) {
    uint8_t pingReq[2] = {0xC0, 0x00};
    mqttClient.write(pingReq, 2);
    g_lastMqttPingMs = now;
  }

  while (mqttClient.available() > 0) {
    int hdrRaw = mqttClient.read();
    if (hdrRaw < 0) {
      break;
    }
    uint8_t hdr = static_cast<uint8_t>(hdrRaw);
    uint32_t remLen = 0;
    if (!readMqttRemainingLength(remLen)) {
      break;
    }

    if (remLen > 256) {
      for (uint32_t i = 0; i < remLen && mqttClient.available() > 0; ++i) {
        mqttClient.read();
      }
      continue;
    }

    uint8_t buf[257];
    uint32_t got = 0;
    uint32_t start = millis();
    while (got < remLen && (millis() - start) < 500) {
      int avail = mqttClient.available();
      if (avail > 0) {
        int chunk = mqttClient.read(buf + got, remLen - got);
        if (chunk > 0) {
          got += static_cast<uint32_t>(chunk);
        }
      } else {
        delay(1);
      }
    }

    uint8_t pktType = hdr & 0xF0;
    if (pktType == 0x30 && got >= 2) {
      uint16_t topicLen = (static_cast<uint16_t>(buf[0]) << 8) | buf[1];
      if (2U + topicLen <= got) {
        String topic;
        topic.reserve(topicLen);
        for (uint16_t i = 0; i < topicLen; ++i) {
          topic += static_cast<char>(buf[2 + i]);
        }

        uint32_t payloadOffset = 2U + topicLen;
        uint8_t qos = (hdr >> 1) & 0x03;
        if (qos > 0 && payloadOffset + 2 <= got) {
          payloadOffset += 2;
        }

        String payload;
        for (uint32_t i = payloadOffset; i < got; ++i) {
          payload += static_cast<char>(buf[i]);
        }
        applyMqttMessage(topic, payload);
      }
    }
  }
}

// ============================================================================
// Arduino Entry Points
// ============================================================================
void setup() {
  pinMode(LED_PIN, OUTPUT);
  pinMode(RELAY_PIN, OUTPUT);
  applyOutputs();

  Serial.begin(UART_BAUD);
  Serial1.begin(UART_BAUD, SERIAL_8N1, UART1_RX_PIN, UART1_TX_PIN);

#if USE_DHT22
  dht.begin();
#endif
  refreshTemperature();

  WiFi.mode(WIFI_STA);
  WiFi.begin(WIFI_SSID, WIFI_PASS);

  httpServer.on("/iot/lamp/on", HTTP_GET, handleHttpLampOn);
  httpServer.on("/iot/lamp/off", HTTP_GET, handleHttpLampOff);
  httpServer.on("/iot/status", HTTP_GET, handleHttpStatus);
  httpServer.begin();

  udpServer.begin(UDP_PORT);
}

void loop() {
  pollUartStream(Serial, g_usbLine);
  pollUartStream(Serial1, g_com2Line);

  httpServer.handleClient();
  pollUdpServer();
  pollMqtt();

  uint32_t now = millis();
  if (now - g_lastSensorMs >= 2000) {
    g_lastSensorMs = now;
    refreshTemperature();
  }

  if (now - g_lastWifiCheckMs >= 10000) {
    g_lastWifiCheckMs = now;
    if (WiFi.status() != WL_CONNECTED) {
      WiFi.reconnect();
    }
  }
}
