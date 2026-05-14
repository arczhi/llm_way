我想制作一个llm时代的网关 使用rust语言 pingora框架 实现对多个llm上游地址的负载均衡，保证用户稳定访问llm服务，同时提供一个管理台，支持手动添加节点(base_url和api_key 符合openai协议)，并计算每个上游节点的失败次数、成功次数、负载情况

用户使用claude code 指向llm_way 0.0.0.0:29696