# Quick AT Commands

常用 AT 命令快捷文件。命令写成 `- name=command`，用 `##` 标题分组；
也可以用代码围栏包起来。加载方式：

```bash
probex monitor COM3 --quick-file quick-at.md
```

然后在终端里用 `:quick csq` 发送。

## Basic

- ati=ATI
- csq=AT+CSQ
- creg=AT+CREG?
- imei=AT+CGSN
- qcfg?=AT+QCFG="usbcfg"
- qcfg=AT+QCFG="usbcfg",0x2c7c,0x600C,1,1,1,1,1,1
- nat=AT+QCFG="nat",2
- nat?=AT+QCFG="nat"
- usbnet?=AT+QCFG="usbnet"
- usbnet=AT+QCFG="usbnet",3
- cpin=AT+CPIN?

## Network

- cgatt=AT+CGATT?
- cops=AT+COPS?
- cgdcont=AT+CGDCONT?
- servingcell=at+qeng="servingcell"
- call=AT+QNETDEVCTL=1,1,1
- cfun0=AT+CFUN=0
- cfun1=AT+CFUN=1
- cgact=AT+CGACT=1,1
- cgpaddr=AT+CGPADDR=1

## Debug

- debug-asr=AT+QTEST="debug",1
- debug-unisoc=AT+QTEST="debug",4
- apdump-on=AT+QCFG="aprstlevel",0
- cpdump-on=AT+QCFG="modemrstlevel",0
- cpbase-1803=at*cgmr
- cpbase-1903=AT+QBASELINE
- cpbase-unisoc=ATI;+CSUB;+QGMR;+EGMR=0,5;+EGMR=0,7;+EGMR=0,10;+QBASELINE
