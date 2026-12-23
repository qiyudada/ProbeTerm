# data_Open

## 功能

打开 UART 端口，用于串口收发调试。

## 常见问题

- 返回失败时，优先检查端口号、波特率、数据位、停止位和校验位配置。
- 确认端口未被其他进程占用。

## 示例

```c
ret = XX_UART_Open(port, 115200, FC_NONE);
if (ret < 0) {
    // handle error
}
```
